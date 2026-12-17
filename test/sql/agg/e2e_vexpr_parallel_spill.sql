-- End-to-end OLAP (expressions, parallel plans and spills): dictionary-domain keys and CASE keys with FILTER and HAVING, LIKE / NOT LIKE / regexp_replace,
-- deferred JSONB casts over rows a filter drops, ROLLUP with GROUPING and a window over the groups, generic keys (uuid, numeric, attrs->>'seg') under a small
-- work_mem, ordered-set and statistical aggregates, a 64-column sift_table (an index holds at most 32 columns) and the numeric polynomials of TPC-H Q1 / Q6 / Q19. Default cost mode (sift.agg_force = off).
-- Every query returns the same rows with sift.enable_agg on and off, by the planner's choice and forced (ratio_topk_offset with workers: test/t/agg/planner_warm_latency.sh);
-- the plan checks are the ratchet of the OLAP planning phases.
\ir test/common/sql/agg/e2e_suite_base.sql

CREATE TEMP TABLE cases (id text PRIMARY KEY, q text NOT NULL);
INSERT INTO cases VALUES
	('dict_split_case_key', $$SELECT lower(split_part(code, '0', 1)) AS k, CASE WHEN qty > 5 THEN 'big' ELSE 'small' END AS sz, count(*) FILTER (WHERE is_valid) AS valid,
		sum(amount) AS s FROM facts GROUP BY 1, 2 HAVING count(*) > 10$$),
	('like_body_city_distinct', $$SELECT city, count(*) AS n, count(DISTINCT entity_id) AS accounts FROM facts WHERE body LIKE '%alpha%' AND code NOT LIKE 'pre00%'
		GROUP BY city ORDER BY n DESC, city LIMIT 10$$),
	('regexp_replace_city_len', $$SELECT regexp_replace(city, '^city(\d)\d*$', '\1') AS k, avg(length(body)) AS len, count(*) AS n FROM facts WHERE city IS NOT NULL
		GROUP BY 1 HAVING count(*) > 5$$),
	('jsonb_int_cast_filter', $$SELECT t.segment, sum((e.attrs->>'n')::int) AS s, count(*) FILTER (WHERE (e.attrs->>'n')::int > 5) AS big FROM events e
		JOIN dim_accounts a ON a.id = e.entity_id JOIN dim_tiers t ON t.id = a.tier_id WHERE e.kind <> 'bad' GROUP BY 1$$),
	('guarded_case_jsonb_cast', $$SELECT kind, sum(CASE WHEN kind <> 'bad' AND (attrs->>'n')::int > 2 THEN weight ELSE 0 END) AS s, count(*) AS n FROM events GROUP BY 1$$),
	('grouping_channel_tier', $$SELECT channel, tier, GROUPING(channel, tier) AS g, sum(amount) AS s, count(*) FILTER (WHERE is_refund) AS refunds,
		count(DISTINCT entity_id) AS accounts, rank() OVER (PARTITION BY GROUPING(channel, tier) ORDER BY sum(amount) DESC) AS r FROM facts GROUP BY ROLLUP (channel, tier)$$),
	('uuid_jsonb_distinct', $$SELECT tenant_uuid, attrs->>'seg' AS seg, count(DISTINCT user_uuid) AS users, sum(weight) AS w FROM events GROUP BY 1, 2 HAVING count(*) > 2$$),
	('ratio_topk_offset', $$SELECT tenant_uuid, weight - weight % 10 AS bucket, sum(weight) / count(*) AS ratio FROM events GROUP BY 1, 2 ORDER BY ratio DESC, 1, 2 LIMIT 10 OFFSET 2$$),
	('uuid_latency_groupby', $$SELECT user_uuid, latency_ms, count(*) AS n, sum(weight) AS w FROM events GROUP BY 1, 2$$),
	('percentile_cont_stddev', $$SELECT kind, percentile_cont(0.95) WITHIN GROUP (ORDER BY latency_ms) AS p95, stddev_samp(latency_ms) AS sd, avg(score) AS avg_score,
		array_agg(id ORDER BY id) FILTER (WHERE latency_ms > 490) AS slow FROM events GROUP BY kind$$),
	('wide_table_64col_sums', $$SELECT c1 % 4 AS k, sum(c1) AS s1, sum(c2 + 1) AS s2, sum(c3 * 2) AS s3, sum(c10 - c11) AS s4, sum(c20 + c21 + c22) AS s5, sum(c30) AS s6, sum(c40) AS s7,
		sum(c50) AS s8, sum(c60 + c61 + c62 + c63) AS s9, count(*) AS n FROM wide_hits GROUP BY 1$$),
	('refund_status_discount', $$SELECT is_refund, status, sum(qty) AS q, sum(amount) AS base, sum(amount * (1 - discount)) AS disc, sum(amount * (1 - discount) * (1 + tax / 100)) AS charge,
		avg(qty) AS aq, avg(amount) AS aa, avg(discount) AS ad, count(*) AS n FROM facts WHERE occurred_at <= '2024-12-01' GROUP BY 1, 2$$),
	('facts_date_revenue_sum', $$SELECT sum(amount * discount) AS revenue FROM facts WHERE occurred_at >= '2024-01-01' AND occurred_at < '2025-01-01'
		AND discount BETWEEN 0.05 AND 0.07 AND qty < 6$$),
	('facts_category_revenue', $$SELECT sum(f.amount * (1 - f.discount)) AS revenue FROM facts f JOIN dim_categories c ON c.id = f.category_id
		WHERE (c.brand = 'brand1' AND f.qty BETWEEN 1 AND 4 AND f.channel IN ('web', 'store'))
		OR (c.brand = 'brand2' AND f.qty BETWEEN 3 AND 7 AND f.channel = 'phone') OR (c.brand = 'brand3' AND f.qty >= 8)$$);

-- 1. exact parity, every query
SELECT id, nrows(q) AS n, parity(q), parity(q, true) AS forced FROM cases ORDER BY id;
-- S21 under a small work_mem: the forced node spills (uuid_latency_groupby a group per user and latency) and answers as PostgreSQL
SET work_mem = '64kB';
SELECT id, spills(q), parity(q) AS spill_parity, parity(q, true) AS spill_forced FROM cases WHERE id LIKE 'S21%' ORDER BY id;
RESET work_mem;

-- 2. plans
-- PHASE(Q3) EXPECT_PLAN: S18-percentile_cont_stddev vectorized expressions (VOP_DICT_EVAL, lazy JSONB casts) and no parallel or spill cliff
-- PHASE(Q4) EXPECT_PLAN: S23 the 64-column card_shm entry
SELECT id, pushed(q) FROM cases ORDER BY id;

-- 3. diagnostics
SELECT id, why(q) FROM cases ORDER BY id;

DROP SCHEMA e2e_agg CASCADE;
RESET search_path;
DROP EXTENSION pg_sift_helpers;
