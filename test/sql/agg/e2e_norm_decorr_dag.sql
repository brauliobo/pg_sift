-- End-to-end OLAP (normalization, decorrelation, shared scans): CTE diamonds with a FULL JOIN, correlated scalar and EXISTS subqueries, filtered as-of and LIMIT
-- laterals, UNION ALL over sift_table and an InitPlan, INTERSECT / EXCEPT and LEFT JOIN double aggregates. Default cost mode (sift.agg_force = off). Every query
-- returns the same rows with sift.enable_agg on and off; the plan checks are the ratchet of the OLAP planning phases (-- PHASE(Qn) EXPECT_PLAN: the plan that phase locks).
\ir test/common/sql/agg/e2e_suite_base.sql

CREATE TEMP TABLE cases (id text PRIMARY KEY, q text NOT NULL);
INSERT INTO cases VALUES
	('cte_diamond_full_join', $$WITH base AS (SELECT entity_id, extract(year FROM occurred_at)::int AS y, sum(amount) AS s, count(*) AS n FROM facts GROUP BY 1, 2),
		y24 AS (SELECT entity_id, s, n FROM base WHERE y = 2024), y25 AS (SELECT entity_id, s, n FROM base WHERE y = 2025),
		grown AS (SELECT coalesce(a.entity_id, b.entity_id) AS entity_id, a.s AS s24, b.s AS s25 FROM y24 a FULL JOIN y25 b USING (entity_id))
		SELECT g.entity_id, g.s24, g.s25, t.total FROM grown g JOIN (SELECT entity_id, sum(s) AS total FROM base GROUP BY 1) t USING (entity_id)
		WHERE g.s25 IS NULL OR g.s24 IS NULL OR g.s25 > g.s24 / 10$$),
	('corr_scalar_count_subq', $$WITH acc AS (SELECT a.id, a.region_id, (SELECT count(*) FROM facts f WHERE f.entity_id = a.id AND f.is_refund) AS refunds,
		coalesce((SELECT avg(f.amount) FROM facts f WHERE f.entity_id = a.id AND f.qty > 8), 0) AS avg_big FROM dim_accounts a)
		SELECT region_id, sum(refunds) AS refunds, round(sum(avg_big), 6) AS avg_big, count(*) FILTER (WHERE avg_big = 0) AS none_big FROM acc GROUP BY 1$$),
	('corr_scalar_region_subq', $$SELECT f.prod_id, f.id, f.amount FROM facts f WHERE f.region_id = 2
		AND f.amount = (SELECT min(f2.amount) FROM facts f2 WHERE f2.prod_id = f.prod_id AND f2.region_id = 2)$$),
	('exists_account_facts', $$SELECT a.region_id, count(*) AS n FROM dim_accounts a WHERE EXISTS (SELECT 1 FROM facts f WHERE f.entity_id = a.id AND f.qty > a.tier_id * 2)
		AND NOT EXISTS (SELECT 1 FROM facts f WHERE f.entity_id = a.id AND f.is_refund AND f.amount > 240) GROUP BY 1$$),
	('above_avg_amount_subq', $$SELECT f.region_id, count(*) AS n, sum(f.amount) AS s FROM facts f WHERE f.amount > (SELECT avg(amount) FROM facts WHERE is_valid)
		AND NOT EXISTS (SELECT 1 FROM bridge_links b WHERE b.entity_id = f.entity_id AND b.target_id = f.prod_id) GROUP BY 1$$),
	('lateral_unit_val_sum', $$SELECT f.prod_id, count(*) AS n, sum(f.amount * q.unit_val) AS s FROM facts f CROSS JOIN LATERAL (SELECT q.unit_val FROM quotes q
		WHERE q.prod_id = f.prod_id AND q.active AND q.occurred_at <= f.occurred_at ORDER BY q.occurred_at DESC LIMIT 1) q GROUP BY 1$$),
	('lateral_top_fact_per_acc', $$SELECT a.id, l.fid, l.amount FROM dim_accounts a CROSS JOIN LATERAL (SELECT f.id AS fid, f.amount FROM facts f JOIN dim_categories c ON c.id = f.category_id
		WHERE f.entity_id = a.id AND c.brand = 'brand1' ORDER BY f.amount DESC, f.id LIMIT 3) l WHERE a.region_id = 2$$),
	('period_rate_range_join', $$SELECT p.id, count(*) AS n, sum(f.amount * p.rate) AS s FROM facts f JOIN dim_periods p
		ON p.prod_id = f.prod_id AND f.occurred_at >= p.valid_from AND f.occurred_at < p.valid_to WHERE p.rate > 1.2 GROUP BY 1$$),
	('union_facts_tbl_channel', $$SELECT channel, count(*) AS n, sum(amount) AS s FROM (SELECT channel, amount FROM facts_tbl WHERE amount > (SELECT avg(amount) FROM facts)
		UNION ALL SELECT channel, amount FROM facts WHERE is_refund) u GROUP BY 1$$),
	('intersect_web_entity', $$SELECT entity_id FROM facts WHERE channel = 'web' AND qty > 6 INTERSECT SELECT entity_id FROM facts_tbl WHERE channel = 'store' AND qty > 6
		EXCEPT SELECT entity_id FROM facts WHERE is_refund AND channel = 'phone'$$),
	('intersect_all_region', $$SELECT region_id, count(*) AS n FROM (SELECT region_id, entity_id FROM facts INTERSECT ALL SELECT region_id, entity_id FROM facts_tbl WHERE qty < 5) x GROUP BY 1$$),
	('left_join_custdist_subq', $$SELECT c_count, count(*) AS custdist FROM (SELECT a.id, count(f.id) AS c_count FROM dim_accounts a
		LEFT JOIN facts f ON f.entity_id = a.id AND f.channel <> 'phone' AND f.qty > 3 GROUP BY a.id) c GROUP BY c_count$$),
	('union_facts_and_parts', $$WITH u AS (SELECT region_id, amount FROM facts UNION ALL SELECT region_id, amount FROM facts_part)
		SELECT u.region_id, r.continent, avg(u.amount) AS a, count(*) AS n FROM u LEFT JOIN dim_regions r ON r.id = u.region_id AND r.continent <> 'north' GROUP BY 1, 2$$),
	('nested_left_join_tier', $$SELECT a.tier_id, count(f.id) AS n, sum(f.amount) AS s FROM dim_accounts a LEFT JOIN (facts f LEFT JOIN dim_categories c ON c.id = f.category_id)
		ON f.entity_id = a.id AND c.brand = 'brand2' GROUP BY 1$$);

-- 1. exact parity, every query
SELECT id, nrows(q) AS n, parity(q), parity(q, true) AS forced FROM cases ORDER BY id;

-- 2. plans
-- PHASE(Q0) EXPECT_PLAN: cte_diamond_full_join explain_why names every arm of the diamond; cte_diamond_full_join-S12 stay on the normal plan (left_join_custdist_subq runs a Two-Level Aggregate only forced)
-- PHASE(Q1) EXPECT_PLAN: S08, S10, S12 fixed-point normalization and union_partial AVG (union_facts_and_parts)
-- PHASE(Q2) EXPECT_PLAN: S08-S10 decorrelated (NK unnest) and the as-of join (lateral_unit_val_sum)
-- PHASE(Q3) EXPECT_PLAN: cte_diamond_full_join, S11 one shared scan (SiftScanHub) for the arms of facts and facts_tbl
SELECT id, pushed(q) FROM cases ORDER BY id;

-- 3. diagnostics: the refusal slugs of every arm sift.explain_why plans
SELECT id, why(q) FROM cases ORDER BY id;
SELECT count(*) > 1 AS s07_arms FROM sift.explain_why((SELECT q FROM cases WHERE id = 'cte_diamond_full_join'));

DROP SCHEMA e2e_agg CASCADE;
RESET search_path;
DROP EXTENSION pg_sift_helpers;
