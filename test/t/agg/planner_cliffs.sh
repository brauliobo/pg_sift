#!/usr/bin/env bash
# tap: pooled
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP included columns require Format 2'; exit 0; fi

plan 37
node_init cliffs 1 "autovacuum = off
max_parallel_workers_per_gather = 0"
node_start cliffs || bail "start failed"
sql cliffs "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_helpers" "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE fact (k int, id int, v int) USING sift_table" \
	"INSERT INTO fact SELECT i % 37, i, i % 19 FROM generate_series(1, 24000) i" \
	"CREATE TABLE small_dim (k int PRIMARY KEY, v int)" \
	"INSERT INTO small_dim SELECT i, i FROM generate_series(1, 36) i" \
	"CREATE TABLE large_dim (k int, v int)" \
	"INSERT INTO large_dim SELECT i % 1600 + 1, i FROM generate_series(1, 6400) i" \
	"CREATE INDEX large_dim_k ON large_dim (k)" \
	"CREATE TABLE duplicate_dim (k int, label text COLLATE \"C\")" \
	"INSERT INTO duplicate_dim SELECT i % 17, 'key' || i % 17 FROM generate_series(1, 1400) i" \
	"CREATE TABLE exprs (id int, k int, n numeric, r real, ts timestamptz, active boolean, body text)" \
	"INSERT INTO exprs SELECT i, CASE WHEN i % 11 <> 0 THEN i % 37 END,
	  CASE i % 7 WHEN 1 THEN 'NaN'::numeric WHEN 2 THEN NULL ELSE i * 1.001 END,
	  CASE i % 11 WHEN 2 THEN 'NaN'::real WHEN 4 THEN NULL ELSE (i % 103)::real END,
	  '2024-01-01'::timestamptz + i * interval '1 hour', CASE WHEN i % 15 <> 0 THEN i % 5 = 0 END,
	  CASE WHEN i % 2 = 0 THEN 'common' ELSE 'other term' END FROM generate_series(1, 24000) i" \
	"CREATE INDEX exprs_col ON exprs USING sift_col (id, k, n, r, ts, active) INCLUDE (body)" \
	"CREATE INDEX exprs_text ON exprs USING sift (body)" \
	"CREATE TABLE cells (a int NOT NULL, b int NOT NULL, k int, active boolean)" \
	"INSERT INTO cells SELECT i / 100, i % 100, i % 15, i % 2 = 0 FROM generate_series(1, 6000) i" \
	"CREATE UNIQUE INDEX cells_key ON cells (a, b) WHERE active" \
	"CREATE INDEX cells_col ON cells USING sift_col (a, b, k, active)" \
	"VACUUM (ANALYZE, FREEZE) exprs, cells, fact, small_dim, large_dim, duplicate_dim" >/dev/null || bail "setup failed"

has_plan() {
	local result
	result=$(sql cliffs "SET sift.agg_force = on" "SET work_mem = '64kB'" "EXPLAIN (COSTS OFF) $1") || return
	[[ $result == *"$2"* ]] || diag "$result"
	[[ $result == *"$2"* ]]
}

join="FROM fact f LEFT JOIN large_dim d ON d.k = f.k LEFT JOIN small_dim s ON s.k = f.k"
q="SELECT f.k, count(d.v), count(s.v) $join GROUP BY f.k"
check "two independent LEFT joins use lookups under a small budget" has_plan "$q" 'Lookup Joins: d (left), s (left)'
check "oversized LEFT lookup preserves unmatched rows and duplicates" test "$(sql cliffs "SET sift.agg_force = on" "SET work_mem = '64kB'" \
	"SELECT sum(a), sum(b) FROM (SELECT f.k, count(d.v) a, count(s.v) b $join GROUP BY f.k) q")" == '93408|93408'

prepared() {
	sql cliffs "SET sift.agg_force = on" "SET plan_cache_mode = force_generic_plan" "$@"
}

q="PREPARE keys (int[]) AS SELECT count(*) FROM fact WHERE k = ANY (\$1)"
out=$(prepared "$q" "EXPLAIN (COSTS OFF) EXECUTE keys('{1,3}')" "EXECUTE keys('{1,3,NULL}')" "EXECUTE keys('{}')" "EXECUTE keys(NULL)")
check "table scan binds an external array as a scan key" test "$out" != "${out//'Pushed Filter: (k = ANY ($1))'/}"
check "external scan keys preserve NULL arrays, NULL elements and empty arrays" test "${out##*$'Aggregates: count(*)\n'}" == $'1298\n0\n0'

q="PREPARE keys (int[]) AS SELECT count(d.v) FROM fact f JOIN large_dim d ON d.k = f.k WHERE f.k = ANY (\$1)"
out=$(prepared "$q" "EXPLAIN (COSTS OFF) EXECUTE keys('{1,3}')")
check "the dimension index probes the keys of a generic array" test "$out" != "${out//'Index Cond: (k = ANY ($1))'/}"

q="PREPARE best (bigint, bigint) AS SELECT f.k, count(d.v) $join GROUP BY f.k ORDER BY count(d.v) DESC, f.k LIMIT \$1 OFFSET \$2"
out=$(prepared "$q" "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) EXECUTE best(2,1)")
check "ordered join groups use the execution's LIMIT plus OFFSET" test "$out" != "${out//'Group Bound: 3'/}"
check "a generic NULL LIMIT keeps all groups after the offset" test "$(prepared "$q" "CREATE TEMP TABLE winners AS EXECUTE best(NULL, 1)" "SELECT count(*) FROM winners")" == '36'

parallel_topk() {
	sql cliffs "SET max_parallel_workers_per_gather = 2" "SET sift.test_agg_par_min_rows = 0" "SET parallel_setup_cost = 0" \
		"SET parallel_tuple_cost = 0" "SET sift.agg_force = on" "$@"
}
q="SELECT k, count(*) FROM fact GROUP BY k ORDER BY count(*) DESC, k LIMIT 3"
out=$(parallel_topk "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) $q")
check "parallel Top-K merges the workers' ordered groups" test "$out" != "${out//Gather Merge/}"
check "parallel group winners match the normal plan" test "$(parallel_topk "$q")" == "$(sql cliffs "SET sift.enable_agg = off" "$q")"
out=$(parallel_topk "SET plan_cache_mode = force_generic_plan" \
	"PREPARE best (bigint) AS ${q%3}\$1" \
	"EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) EXECUTE best(3)")
check "parallel aggregation binds a generic group limit at execution" test "$out" != "${out//'Group Bound: 3'/}"


sql cliffs "CREATE TABLE groups (g int, v float8, doc jsonb)" \
	"INSERT INTO groups SELECT i % 7, i % 11, jsonb_build_array(jsonb_build_object('qty', i % 9)) FROM generate_series(1, 3000) i" \
	"CREATE INDEX groups_col ON groups USING sift_col (g, v, doc) WITH (key_order = 'g', preagg = 'off', paths = 'doc[]{qty int4}')" \
	"CREATE TABLE hashed_groups AS SELECT g, v FROM groups" \
	"CREATE INDEX ON hashed_groups USING sift_col (g, v) WITH (key_order = 'off', preagg = 'off')" \
	"VACUUM (FREEZE, ANALYZE) groups, hashed_groups" >/dev/null || bail "parallel safety setup failed"
matches() { [[ $1 == $2 ]]; }
for agg in sum avg; do
	q="SELECT g, $agg(v) FROM groups GROUP BY g ORDER BY g"
	out=$(parallel_topk "RESET sift.test_agg_par_min_rows" "SET debug_parallel_query = on" "EXPLAIN (VERBOSE, COSTS OFF) $q")
	check "a streaming $agg can run below Gather" matches "$out" "*Single Copy: true*Custom Scan (Sift Streaming Aggregate)*"
	out=$(parallel_topk "RESET sift.test_agg_par_min_rows" "SET debug_parallel_query = on" "SET sift.agg_exact_float = on" "EXPLAIN (VERBOSE, COSTS OFF) $q")
	check "an exact streaming $agg stays in the leader" matches "$out" "Custom Scan (Sift Streaming Aggregate)*"

	arm="SELECT g, $agg(v) FROM hashed_groups GROUP BY g"
	q="($arm) UNION ALL ($arm)"
	out=$(parallel_topk "RESET sift.test_agg_par_min_rows" "EXPLAIN (VERBOSE, COSTS OFF) $q")
	check "a grouped $agg can run in Parallel Append" matches "$out" "*Parallel Append*Custom Scan (Sift Aggregate)*"
	out=$(parallel_topk "RESET sift.test_agg_par_min_rows" "SET sift.agg_exact_float = on" "EXPLAIN (VERBOSE, COSTS OFF) $q")
	check "an exact grouped $agg keeps both branches in the leader" matches "$out" "Append*Custom Scan (Sift Aggregate)*sift.agg_exact_float*"
done

restricted_elem() {
	parallel_topk "SET debug_parallel_query = on" "CREATE TEMP TABLE leader_only (id int)" \
		"CREATE FUNCTION pg_temp.qty_ok(qty int) RETURNS bool LANGUAGE plpgsql IMMUTABLE PARALLEL RESTRICTED AS
		\$\$BEGIN PERFORM FROM leader_only; RETURN qty <> 0; END\$\$" "$@"
}
q="SELECT * FROM (SELECT g, count(*) FROM groups CROSS JOIN LATERAL jsonb_to_recordset(doc) e(qty int)
	WHERE pg_temp.qty_ok(e.qty) GROUP BY g OFFSET 0) a"
out=$(restricted_elem "EXPLAIN (VERBOSE, COSTS OFF) $q")
check "a restricted element filter keeps its Sift aggregate in the leader" matches "$out" "Custom Scan (Sift Aggregate)*Parallel Restriction:*not parallel safe*"
check "the element filter reads its leader-local table" test "$(restricted_elem "SELECT sum(count) FROM ($q) a")" == 2667

sql cliffs "CREATE TABLE outer_fact (id int, v int)" "INSERT INTO outer_fact VALUES (1, 2), (2, NULL)" \
	"CREATE INDEX outer_fact_col ON outer_fact USING sift_col (id, v, (coalesce(v, 11)))" \
	"CREATE TABLE outer_dim (id int PRIMARY KEY)" "INSERT INTO outer_dim VALUES (1), (3)" \
	"VACUUM (FREEZE, ANALYZE) outer_fact, outer_dim" >/dev/null || bail "outer join setup failed"
q="SELECT coalesce(f.v, 11), count(*) FROM outer_fact f FULL JOIN outer_dim d USING (id) GROUP BY 1 ORDER BY 1"
out=$(sql cliffs "SET sift.agg_force = on" "EXPLAIN (COSTS OFF) $q" "$q")
check "a stored non-strict expression preserves the unmatched dimension group" matches "$out" "*Lookup Joins: d (full)*"$'\n2|1\n11|2'

out=$(sql cliffs "SELECT reason FROM sift.explain_why(\$\$SELECT count(*) FROM groups WHERE false\$\$) WHERE arm = 'single'")
check "a known-empty aggregate input has a refusal reason" matches "$out" "*PostgreSQL proved the input holds no row*"


keys=$(printf '%s,' {1..1500})
q="SELECT count(*) FILTER (WHERE k IN (${keys%,})), sum(v) FILTER (WHERE k <> ALL (ARRAY[]::int[])) FROM fact WHERE id BETWEEN 13 AND 3000"
check "filtered aggregates preserve large membership and empty ALL under a row mask" tap_same_answers cliffs "$q"

list="1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16"
q="SELECT count(*), sum(id) FROM exprs WHERE (k NOT IN (1, 2, NULL) OR r IN ($list)) AND n IS DISTINCT FROM 'NaN'::numeric"
check "long IN under OR, float4 and distinct numeric use a Sift aggregate" has_plan "$q" 'Sift Aggregate'
check "vectorized membership and distinct preserve NaN and NULL" tap_same_answers cliffs "$q"
vm_matches() {
	test "$(sql cliffs "SELECT sift._test_agg_filter('exprs_col', \$\$ $1 \$\$) =
		(SELECT coalesce(array_agg(id::bigint ORDER BY id), '{}') FROM exprs WHERE $1)")" == t
}
q="SELECT count(*), sum(id) FROM exprs WHERE CASE k WHEN 1 THEN r > 1 WHEN 2 THEN r > 2 WHEN 3 THEN r > 3 WHEN 4 THEN r > 4
  WHEN 5 THEN r > 5 WHEN 6 THEN r > 6 WHEN 7 THEN r > 7 WHEN 8 THEN r > 8 WHEN 9 THEN r > 9 WHEN 10 THEN NULL ELSE false END
  OR date_trunc('DaY', ts, 'UTC') = '2024-01-02 00:00 UTC'::timestamptz"
check "simple CASE with ten arms and mixed-case UTC truncation is planned" has_plan "$q" 'Sift Aggregate'
check "CASE branch selection and explicit UTC match PostgreSQL in the vector machine" vm_matches "${q#* WHERE }"
check "the vector machine uses a long set and an unconstrained numeric comparison" vm_matches \
	"(k NOT IN (1, 2, NULL) OR r IN ($list)) AND n IS DISTINCT FROM 'NaN'::numeric"
q="SELECT count(*) FROM exprs WHERE (id >= 1 AND id >= 45 AND id <= 100 AND id <= 63) OR (id >= 1001 AND id <= 1010)"
check "bounds intersect repeated lower and upper limits in an OR arm" tap_same_answers cliffs "$q"

q="SELECT count(*), sum(f.v) FROM fact f JOIN duplicate_dim d ON d.k = f.k"
check "a lookup with over 1024 rows but few distinct keys joins exactly" tap_same_answers cliffs "$q"

q="SELECT k, count(*), sum(n) FROM (SELECT a, b, k, count(*) n FROM cells WHERE active GROUP BY a,b,k) c GROUP BY k"
check "two-level grouping recognizes the implied composite unique index" has_plan "$q" 'Sift Two-Level Aggregate'
check "unordered two-level groups match PostgreSQL" tap_same_answers cliffs "$q"

q="SELECT id, body FROM exprs WHERE active AND id BETWEEN 1001 AND 1100 AND body @@> 'common' ORDER BY sift.score(ctid) DESC LIMIT 4"
check "hybrid ranking can use a covering column store and a bare boolean" has_plan "$q" 'Sift Hybrid Scan'
check "hybrid boolean is pushed instead of a residual filter" has_plan "$q" 'active = true'
q="SELECT count(*) FROM exprs WHERE NOT active AND id BETWEEN 1001 AND 1100 AND body @@> 'common'"
check "hybrid folds the negated boolean" has_plan "$q" 'Pushed Filter: (active = false)'
q="SELECT count(*) FROM exprs WHERE NOT active AND id BETWEEN 1001 AND 1100 AND body @@> 'common'"
check "hybrid boolean matches PostgreSQL's handling of NULL" test "$(sql cliffs "$q")" == "$(sql cliffs "SET sift.enable_scan = off" "$q")"
check "the server is up" test "$(sql cliffs "SELECT 1")" == '1'
finish
