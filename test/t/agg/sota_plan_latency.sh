#!/usr/bin/env bash
# tap: pooled
# Warm planning of the SOTA suite (test/sql/agg/sota_*.sql, the schema of test/common/sql/agg/sota_base.sql): a point lookup (S01), the cyclic eight-table join
# over three column indexes (S17), the 64-column sift_table (S23), GROUPING SETS over a month key (S24) and the twelve-CTE report over 64 partitions (S30).
# After one warm-up, each plan must read no shared blocks and repeat the same join and metadata work. Timing is diagnostic.
# With four workers (sift.test_agg_par_min_rows = 0: the fixture holds one granule), the forced
# sift_table scan of S05 and the ratio Top-K of S21b launch workers under the node and answer as PostgreSQL.
if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING-1} ]] || { echo '1..0 # SKIP needs testing planner counters and sift.agg_force'; exit 0; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

REPO=${SIFT_REPO:?}
plan 14
node_init spl 73 "autovacuum = off"
node_start spl || bail "start failed"
sql spl "CREATE EXTENSION pg_sift" >/dev/null || bail "extension failed"
sql spl <"$REPO/test/common/sql/agg/sota_base.sql" >/dev/null || bail "fixture failed"
major=$(sql spl "SELECT current_setting('server_version_num')::int / 10000")
sql spl "CREATE FUNCTION sota.plan_work() RETURNS text AS 'pg_sift', 'sift_test_plan_work' LANGUAGE C" >/dev/null || bail "counter setup failed"
sql spl "SET search_path = sota, public" \
	"CREATE FUNCTION warm_plan(q text) RETURNS TABLE(ms numeric, shared_read bigint, work text) LANGUAGE plpgsql AS \$\$
	DECLARE j json;
	BEGIN
		FOR i IN 1..6 LOOP
			EXECUTE 'EXPLAIN (FORMAT JSON, BUFFERS, SUMMARY) ' || q INTO j;
			work := plan_work();
			ms := (j -> 0 ->> 'Planning Time')::numeric;
			shared_read := (j -> 0 -> 'Planning' ->> 'Shared Read Blocks')::bigint;
			IF i > 1 THEN RETURN NEXT; END IF;
		END LOOP;
	END \$\$" >/dev/null || bail "setup failed"

S01="SELECT count(*) AS n, sum(amount) AS s FROM facts WHERE entity_id = 42 AND occurred_at >= '2024-03-01' AND occurred_at < '2024-09-01'"
S17="SELECT t.segment, r.continent, count(*) AS n, min(f.amount) AS lo, max(b.id) AS hi FROM facts f JOIN dim_accounts a ON a.id = f.entity_id
	JOIN bridge_links b ON b.entity_id = f.entity_id JOIN dim_accounts a2 ON a2.id = b.target_id AND a2.region_id = f.region_id
	JOIN dim_tiers t ON t.id = a.tier_id JOIN dim_regions r ON r.id = a2.region_id JOIN dim_categories c ON c.id = f.category_id
	JOIN scope_pairs p ON p.member_id = a.id AND p.scope_key = 4 WHERE c.brand = 'brand4' GROUP BY 1, 2"
S23="SELECT c1 % 4 AS k, sum(c1) AS s1, sum(c2 + 1) AS s2, sum(c3 * 2) AS s3, sum(c10 - c11) AS s4, sum(c20 + c21 + c22) AS s5, sum(c30) AS s6, sum(c40) AS s7,
	sum(c50) AS s8, sum(c60 + c61 + c62 + c63) AS s9, count(*) AS n FROM wide_hits GROUP BY 1"
S24="SELECT date_trunc('month', occurred_at) AS m, channel, count(*) FILTER (WHERE channel = 'web') AS web, count(*) AS n, sum(amount) AS s FROM facts
	GROUP BY GROUPING SETS ((1, 2), (1), ())"
S30="WITH
	p_month AS (SELECT date_trunc('month', occurred_at) AS m, region_id, sum(amount) AS s, count(*) AS n FROM facts_part GROUP BY 1, 2),
	p_scope AS (SELECT f.region_id, count(*) AS n FROM facts_part f JOIN scope_pairs p ON p.member_id = f.entity_id WHERE p.scope_key = 4 GROUP BY 1),
	f_month AS (SELECT date_trunc('month', occurred_at) AS m, region_id, sum(amount) AS s FROM facts GROUP BY 1, 2),
	f_cat AS (SELECT f.region_id, c.brand, sum(f.qty) AS q FROM facts f JOIN dim_categories c ON c.id = f.category_id GROUP BY 1, 2),
	f_top AS (SELECT region_id, max(q) AS q FROM f_cat GROUP BY 1),
	f_brand AS (SELECT c.region_id, min(c.brand) AS brand FROM f_cat c JOIN f_top t ON t.region_id = c.region_id AND t.q = c.q GROUP BY 1),
	acc AS (SELECT a.region_id, t.segment, count(*) AS accounts FROM dim_accounts a JOIN dim_tiers t ON t.id = a.tier_id GROUP BY 1, 2),
	acc_hi AS (SELECT region_id, sum(accounts) AS accounts FROM acc WHERE segment = 'hi' GROUP BY 1),
	both_arms AS (SELECT m, region_id, s, 'part' AS src FROM p_month UNION ALL SELECT m, region_id, s, 'full' FROM f_month),
	blend AS (SELECT region_id, src, sum(s) AS s FROM both_arms GROUP BY 1, 2),
	share AS (SELECT p.region_id, p.s AS part_s, f.s AS full_s FROM blend p JOIN blend f ON f.region_id = p.region_id AND f.src = 'full' WHERE p.src = 'part'),
	report AS (SELECT r.id AS region_id, r.continent, s.part_s, s.full_s, b.brand, h.accounts, ps.n AS scoped FROM dim_regions r
		LEFT JOIN share s ON s.region_id = r.id LEFT JOIN f_brand b ON b.region_id = r.id LEFT JOIN acc_hi h ON h.region_id = r.id
		LEFT JOIN p_scope ps ON ps.region_id = r.id)
	SELECT * FROM report"

# Expected work per warm plan: join candidates, scope specs, pair legs, recorded btrees, lateral copies, planner passes.
latency() {
	local out ms read work
	out=$(sql spl "SET search_path = sota, public" "SELECT min(ms), max(shared_read), string_agg(DISTINCT work, ';') FROM warm_plan(\$q\$$2\$q\$)")
	IFS='|' read -r ms read work <<<"$out"
	diag "$1: warm planning ${ms} ms, ${read} shared blocks read, PG$major work $work"
	check "$1 reads no shared block to plan once warm" test "$read" == 0
	check "$1 repeats the PG$major planner work ($3)" test "$work" == "$3"
}

case $major in
	17|18|19)
		latency S01 "$S01" 0,1,0,0,0,1
		latency S17 "$S17" 1220,15,2,0,0,1
		latency S23 "$S23" 0,0,0,0,0,1
		latency S24 "$S24" 0,1,0,0,0,1
		latency S30 "$S30" 48,68,4,0,0,1
		;;
	*) bail "no planner work baseline for PG$major" ;;
esac

S05="SELECT channel, tier, count(*) AS n, sum(amount) AS s, avg(latency_ms) AS a, count(DISTINCT entity_id) AS accounts FROM facts_tbl GROUP BY 1, 2"
S21b="SELECT tenant_uuid, weight - weight % 10 AS bucket, sum(weight) / count(*) AS ratio FROM events GROUP BY 1, 2 ORDER BY ratio DESC, 1, 2 LIMIT 10 OFFSET 2"
PAR=("SET search_path = sota, public" "SET sift.test_agg_par_min_rows = 0" "SET max_parallel_workers_per_gather = 4" "SET parallel_setup_cost = 0"
	"SET parallel_tuple_cost = 0" "SET min_parallel_table_scan_size = 0" "SET min_parallel_index_scan_size = 0" "SET sift.agg_force = on")

parallel_node() { grep -q 'Parallel Custom Scan (Sift' <<<"$1" && grep -qE 'Workers Launched: [1-9]' <<<"$1"; }
# workers NAME QUERY: the forced plan launches workers under the Sift node, and answers as with sift.enable_agg off
workers() {
	local out
	out=$(sql spl "${PAR[@]}" "SELECT sift_helpers.plan_text(\$q\$$2\$q\$, true)")
	check "$1 launches workers under the Sift node" parallel_node "$out"
	out=$(sql spl "${PAR[@]}" "SELECT parity(\$q\$$2\$q\$, true)")
	check "$1 answers with workers as PostgreSQL" test "$out" == same
}

workers S05 "$S05"
workers S21b "$S21b"
finish
