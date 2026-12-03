#!/usr/bin/env bash
# tap: pooled
# Parallel compute-thread GROUP BY and COUNT(DISTINCT) with ~1% NULLs in keys and aggregate columns
# on Format 2.0 sift_col and sift_table: asserts >= 2 compute threads, >= 16 granules folded by
# threads, 0 serial fallbacks/replays, exact EXCEPT ALL and NULLS LAST parity vs PG SeqScan,
# exact all-NULL group semantics, and 0 sift.check problems.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

ROWS=64000
plan 23
node_init pnz 68 "autovacuum = off
sift.test_limits = 'f2_granule_rows=2048'"
node_start pnz || bail "start failed"

sql pnz "CREATE EXTENSION pg_sift" >/dev/null || bail "extension failed"
sql pnz \
	"DO \$\$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END \$\$" \
	"CREATE TABLE facts (id int NOT NULL, entity_id int4, dim_code text COLLATE \"C\", metric_i int4, metric_f float8) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT i,
		CASE WHEN i % 100 = 0 THEN NULL WHEN i % 1000 = 1 THEN 999 ELSE (i * 37) % 300 END,
		CASE WHEN i % 100 = 7 THEN NULL WHEN i % 1000 = 1 THEN 'all_null' ELSE 'd_' || ((i * 13) % 300) END,
		CASE WHEN i % 1000 = 1 OR i % 100 = 13 THEN NULL ELSE (i * 17) % 1000 - 500 END,
		CASE WHEN i % 1000 = 1 OR i % 100 = 23 THEN NULL ELSE ((i * 29) % 1000)::float8 / 4.0 END
	 FROM generate_series(1, $ROWS) i" \
	"CREATE INDEX facts_idx ON facts USING sift_col (id, entity_id, dim_code, metric_i, metric_f)" \
	"VACUUM (FREEZE, ANALYZE) facts" \
	"CREATE TABLE facts_tbl (id int NOT NULL, entity_id int4, dim_code text COLLATE \"C\", metric_i int4, metric_f float8) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts_tbl SELECT * FROM facts" \
	"VACUUM (FREEZE, ANALYZE) facts_tbl" >/dev/null || bail "load failed"

# Force single-process backend so compute threads run directly (not PG Gather workers),
# with max_parallel_workers_per_gather = 2 -> sift_par_pool_threads() = 3 (>= 2).
SET=(
	"SET sift.agg_force = on"
	"SET sift.gpu = off"
	"SET work_mem = '128MB'"
	"SET max_parallel_workers = 8"
	"SET max_parallel_workers_per_gather = 2"
	"SET parallel_setup_cost = 10000000"
	"SET parallel_tuple_cost = 10000000"
)

# gate_query LABEL QUERY: asserts >= 16 granules folded on >= 2 threads, 0 replayed granules
# (both DEBUG1 and EXPLAIN JSON), 0 EXCEPT ALL diffs vs sift.enable_agg = off, and exact
# ordered row output (including NULLS LAST) vs sift.enable_agg = off.
gate_query() {
	local label=$1 q=$2 dbg folded_line grans threads replayed_dbg exp_json ex_folded ex_replayed
	local diff_cnt got_ord want_ord

	dbg=$(sql pnz "${SET[@]}" "SET sift.enable_agg = on" "SET client_min_messages = debug1" "$q" 2>&1) || {
		out=$dbg; not_ok "$label: query failed"; return 1
	}
	folded_line=$(awk '/sift agg: [0-9]+ granules on [0-9]+ threads, folded by the threads/ { line = $0 } END { print line }' <<<"$dbg")
	grans=$(awk '{ for (i = 1; i <= NF; i++) if ($i == "granules") { print $(i-1); exit } }' <<<"$folded_line")
	threads=$(awk '{ for (i = 1; i <= NF; i++) if ($i == "threads,") { print $(i-1); exit } }' <<<"$folded_line")
	replayed_dbg=$(awk '/replayed by the scan/ { n++ } END { print n + 0 }' <<<"$dbg")

	exp_json=$(sql pnz "${SET[@]}" "SET sift.enable_agg = on" \
		"EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) $q") || {
		out=$exp_json; not_ok "$label: explain failed"; return 1
	}
	ex_folded=$(sql pnz "SELECT coalesce(jsonb_path_query_first(\$\$${exp_json}\$\$::jsonb, '\$.**.\"Folded By Threads\"')::bigint, 0)")
	ex_replayed=$(sql pnz "SELECT coalesce(jsonb_path_query_first(\$\$${exp_json}\$\$::jsonb, '\$.**.\"Replayed After Threading\"')::bigint, 0)")

	diff_cnt=$(sql pnz "${SET[@]}" \
		"SET sift.enable_agg = on" "CREATE TEMP TABLE got AS $q" \
		"SET sift.enable_agg = off" "CREATE TEMP TABLE want AS $q" \
		"SELECT (SELECT count(*) FROM (TABLE got EXCEPT ALL TABLE want) a) + (SELECT count(*) FROM (TABLE want EXCEPT ALL TABLE got) b)" | tail -n 1)

	got_ord=$(sql pnz "${SET[@]}" "SET sift.enable_agg = on" "$q")
	want_ord=$(sql pnz "${SET[@]}" "SET sift.enable_agg = off" "$q")

	diag "$label: grans=${grans:-0} threads=${threads:-0} ex_folded=${ex_folded:-0} ex_replayed=${ex_replayed:-0} replayed_dbg=${replayed_dbg:-0} diff=${diff_cnt:-err}"
	out="grans=${grans:-0} threads=${threads:-0} ex_folded=${ex_folded:-0} ex_replayed=${ex_replayed:-0} replayed_dbg=${replayed_dbg:-0} diff=${diff_cnt:-err}
debug1:
$(awk '/DEBUG:/ { print }' <<<"$dbg")"
	check "$label: >=2 threads, >=16 granules folded, 0 replayed, 0 EXCEPT ALL diffs & NULLS LAST parity" \
		test "${grans:-0}" -ge 16 -a "${threads:-0}" -ge 2 -a "${replayed_dbg:-1}" -eq 0 \
			-a "${ex_folded:-0}" -ge 16 -a "${ex_replayed:-1}" -eq 0 \
			-a "${diff_cnt:-1}" -eq 0 -a "$got_ord" == "$want_ord"
}

for rel in facts facts_tbl; do
	gate_query "$rel GROUP BY entity_id (all aggs)" \
		"SELECT entity_id, count(*) AS c_all, count(metric_i) AS c_i, sum(metric_i) AS s_i, round(avg(metric_f)::numeric, 4) AS a_f, min(metric_i) AS mn_i, max(metric_f) AS mx_f FROM $rel GROUP BY entity_id ORDER BY entity_id NULLS LAST"

	gate_query "$rel GROUP BY dim_code (all aggs)" \
		"SELECT dim_code, count(*) AS c_all, count(metric_i) AS c_i, sum(metric_i) AS s_i, round(avg(metric_f)::numeric, 4) AS a_f, min(metric_i) AS mn_i, max(metric_f) AS mx_f FROM $rel GROUP BY dim_code ORDER BY dim_code NULLS LAST"

	gate_query "$rel GROUP BY entity_id, dim_code (all aggs)" \
		"SELECT entity_id, dim_code, count(*) AS c_all, count(metric_i) AS c_i, sum(metric_i) AS s_i, round(avg(metric_f)::numeric, 4) AS a_f, min(metric_i) AS mn_i, max(metric_f) AS mx_f FROM $rel GROUP BY entity_id, dim_code ORDER BY entity_id NULLS LAST, dim_code NULLS LAST"

	gate_query "$rel GROUP BY entity_id COUNT(DISTINCT dim_code) + count/sum" \
		"SELECT entity_id, count(*) AS c_all, count(metric_i) AS c_i, sum(metric_i) AS s_i, count(DISTINCT dim_code) AS d_dim FROM $rel GROUP BY entity_id ORDER BY entity_id NULLS LAST"

	gate_query "$rel GROUP BY dim_code COUNT(DISTINCT entity_id) + count/sum" \
		"SELECT dim_code, count(*) AS c_all, count(metric_i) AS c_i, sum(metric_i) AS s_i, count(DISTINCT entity_id) AS d_ent FROM $rel GROUP BY dim_code ORDER BY dim_code NULLS LAST"

	gate_query "$rel GROUP BY entity_id, dim_code COUNT(DISTINCT metric_i)" \
		"SELECT entity_id, dim_code, count(*) AS c_all, count(DISTINCT metric_i) AS d_mi FROM $rel GROUP BY entity_id, dim_code ORDER BY entity_id NULLS LAST, dim_code NULLS LAST"

	gate_query "$rel ungrouped COUNT(DISTINCT dim_code) + count/sum" \
		"SELECT count(*) AS c_all, count(metric_i) AS c_i, sum(metric_i) AS s_i, count(DISTINCT dim_code) AS d_dim FROM $rel WHERE entity_id < 290"

	gate_query "$rel ungrouped COUNT(DISTINCT entity_id) + count/sum" \
		"SELECT count(*) AS c_all, count(metric_i) AS c_i, sum(metric_i) AS s_i, count(DISTINCT entity_id) AS d_ent FROM $rel WHERE dim_code <> 'd_0'"

	all_null_row=$(sql pnz "${SET[@]}" "SET sift.enable_agg = on" \
		"SELECT (c_all = 64 AND c_i = 0 AND s_i IS NULL AND a_f IS NULL AND mn_i IS NULL AND mx_f IS NULL)
		 FROM (SELECT entity_id, count(*) AS c_all, count(metric_i) AS c_i, sum(metric_i) AS s_i, avg(metric_f) AS a_f, min(metric_i) AS mn_i, max(metric_f) AS mx_f FROM $rel GROUP BY entity_id) g
		 WHERE g.entity_id = 999")
	out=$all_null_row
	check "$rel all-NULL metric group (entity_id=999): count(*)=64, count(col)=0, sum/avg/min/max IS NULL" test "$all_null_row" == "t"

	all_null_dist=$(sql pnz "${SET[@]}" "SET sift.enable_agg = on" \
		"SELECT (c_all = 64 AND c_i = 0 AND s_i IS NULL AND d_mi = 0)
		 FROM (SELECT entity_id, count(*) AS c_all, count(metric_i) AS c_i, sum(metric_i) AS s_i, count(DISTINCT metric_i) AS d_mi FROM $rel GROUP BY entity_id) g
		 WHERE g.entity_id = 999")
	out=$all_null_dist
	check "$rel all-NULL metric group (entity_id=999, DISTINCT): count(*)=64, count(col)=0, sum IS NULL, count(DISTINCT)=0" test "$all_null_dist" == "t"
done

chk_idx=$(sql pnz "SELECT count(*) FROM sift.check('facts_idx', true)")
out=$chk_idx
check "sift.check('facts_idx', true) = 0 problems" test "$chk_idx" == "0"

chk_tbl=$(sql pnz "SELECT count(*) FROM sift.check('facts_tbl', true)")
out=$chk_tbl
check "sift.check('facts_tbl', true) = 0 problems" test "$chk_tbl" == "0"

chk_srv=$(sql pnz "SELECT 1")
out=$chk_srv
check "server healthy after parallel NULL queries" test "$chk_srv" == "1"

finish
