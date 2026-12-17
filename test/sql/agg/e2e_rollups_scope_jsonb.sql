-- End-to-end OLAP (rollups, scopes and JSONB): GROUPING SETS over a month key with FILTER, a two-level AVG and ROLLUP over UNION ALL of facts and the 64
-- partitions, scope summaries of several windows, a window cut inside months with a dimension filter and rows changed after the index was built, JSONB
-- ? / @> and jsonb_to_recordset with a LEFT JOIN, BM25 facets and a ranked Top-K. Default cost mode (sift.agg_force = off). Every query returns the same rows
-- with sift.enable_agg on and off; the plan checks are the ratchet of the OLAP planning phases (-- PHASE(Qn) EXPECT_PLAN: the plan that phase locks).
\ir test/common/sql/agg/e2e_suite_base.sql

CREATE TEMP TABLE cases (id text PRIMARY KEY, q text NOT NULL);
INSERT INTO cases VALUES
	('grouping_sets_month', $$SELECT date_trunc('month', occurred_at) AS m, channel, count(*) FILTER (WHERE channel = 'web') AS web, count(*) AS n, sum(amount) AS s FROM facts
		GROUP BY GROUPING SETS ((1, 2), (1), ())$$),
	('two_level_region_avg', $$SELECT region_id, channel, avg(amount) AS a, count(*) AS n FROM (SELECT region_id, channel, amount FROM facts
		UNION ALL SELECT region_id, channel, amount FROM facts_part) u GROUP BY ROLLUP (region_id, channel)$$),
	('values_window_distinct', $$SELECT w.k, count(*) AS n, count(DISTINCT f.entity_id) AS accounts, sum(f.amount) AS s FROM (VALUES (1, daterange('2024-02-01', '2024-03-01')),
		(2, daterange('2024-04-01', '2024-07-01')), (3, daterange('2024-06-15', '2025-01-01'))) w(k, r) JOIN facts f ON f.occurred_at::date <@ w.r
		JOIN scope_pairs p ON p.member_id = f.entity_id WHERE p.scope_key = 5 GROUP BY 1$$),
	('scope_quarter_distinct', $$SELECT date_trunc('quarter', f.occurred_at) AS qtr, count(*) AS n, count(DISTINCT f.entity_id) AS accounts, sum(f.amount) AS s FROM facts f
		JOIN scope_pairs p ON p.member_id = f.entity_id WHERE p.scope_key = 5 GROUP BY 1$$),
	('jsonb_build_obj_account', $$SELECT a.id, jsonb_build_object(a.id, a.status) AS payload, count(*) AS n, sum(f.qty) AS q FROM facts f JOIN dim_accounts a ON a.id = f.entity_id
		JOIN scope_pairs p ON p.member_id = f.entity_id WHERE p.scope_key = 6 AND f.occurred_at >= date_trunc('week', timestamp '2024-05-15') GROUP BY a.id$$),
	('scope_pairs_min_score', $$SELECT count(*) AS n, sum(f.amount) AS s, min(f.score) AS lo FROM facts f JOIN scope_pairs p ON p.member_id = f.entity_id
		JOIN dim_accounts a ON a.id = f.entity_id WHERE p.scope_key = 7 AND a.status = 'open' AND f.occurred_at >= '2024-02-17 13:00' AND f.occurred_at < '2024-06-09 07:00'$$),
	('jsonb_exists_seg_sum', $$SELECT attrs->>'seg' AS seg, count(*) AS n, sum(amount) AS s FROM facts WHERE attrs ? 'items' AND attrs @> '{"flag": true}' GROUP BY 1$$),
	('lateral_jsonb_tag_map', $$SELECT x.type, m.norm_label, count(*) AS n, sum(x.v) AS v FROM facts f CROSS JOIN LATERAL jsonb_to_recordset(f.attrs->'items') x(type text, v int)
		LEFT JOIN tag_mappings m ON m.code = x.type AND m.dim_id = f.region_id GROUP BY 1, 2$$),
	('bm25_alpha_region_agg', $$SELECT channel, count(*) AS n, sum(amount) AS s FROM facts WHERE body @@> 'alpha' AND region_id < 5 GROUP BY 1$$),
	('scope_pairs_fact_rows', $$SELECT f.id, f.channel FROM facts f JOIN scope_pairs p ON p.member_id = f.entity_id WHERE p.scope_key = 3 AND f.body @@> 'beta'
		ORDER BY sift.score(f.ctid) DESC, f.id LIMIT 5$$);

-- 1. exact parity, every query
SELECT id, nrows(q) AS n, parity(q), parity(q, true) AS forced FROM cases ORDER BY id;
-- S28 the BM25 and hybrid nodes (sift.enable_scan on) against the search operator on the heap rows
SELECT id, search_parity(q) FROM cases WHERE id IN ('bm25_alpha_region_agg', 'scope_pairs_fact_rows') ORDER BY id;
-- scope_pairs_min_score and the scope reads again over rows changed after the index was built (the overlay of dirty rows)
UPDATE facts SET amount = amount + 1, score = coalesce(score, 0) - 1 WHERE id % 97 = 0;
DELETE FROM facts WHERE id % 89 = 0;
INSERT INTO facts SELECT id + 5000, entity_id, prod_id, category_id, region_id, occurred_at + interval '3 hours', settled_at, amount, discount, tax, qty, score,
	latency_ms, is_valid, is_refund, channel, status, tier, country, city, code, body, attrs FROM facts WHERE id % 53 = 0;
SELECT id, parity(q) AS dirty_parity, parity(q, true) AS dirty_forced, search_parity(q) AS dirty_search FROM cases WHERE id LIKE 'S26%' OR id IN ('scope_pairs_min_score', 'scope_pairs_fact_rows')
	ORDER BY id;

-- 2. plans
-- PHASE(Q0) EXPECT_PLAN: grouping_sets_month GROUPING SETS with FILTER and S28 (JSONB, BM25 facets, the hybrid Top-K) pushed
-- PHASE(Q1) EXPECT_PLAN: grouping_sets_month Layer A pre-aggregates answer FILTER on rollup dims and date_trunc with GROUPING SETS; two_level_region_avg union_partial AVG under ROLLUP
-- PHASE(Q3) EXPECT_PLAN: two_level_region_avg a parallel Two-Level Aggregate over both arms
-- PHASE(Q4) EXPECT_PLAN: grouping_sets_month-S28 one SiftAggAlgebra: Layer B windows (S26), the three-tier stitch (scope_pairs_min_score), JSONB and BM25 sketches (S28)
SELECT id, pushed(q) FROM cases ORDER BY id;

-- 3. diagnostics
SELECT id, why(q) FROM cases ORDER BY id;

DROP SCHEMA e2e_agg CASCADE;
RESET search_path;
DROP EXTENSION pg_sift_helpers;
