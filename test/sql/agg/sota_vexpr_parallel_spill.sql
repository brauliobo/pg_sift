-- SOTA S18-S23 (expressions, parallel plans and spills): dictionary-domain keys and CASE keys with FILTER and HAVING, LIKE / NOT LIKE / regexp_replace,
-- deferred JSONB casts over rows a filter drops, ROLLUP with GROUPING and a window over the groups, generic keys (uuid, numeric, attrs->>'seg') under a small
-- work_mem, ordered-set and statistical aggregates, a 64-column sift_table (an index holds at most 32 columns) and the numeric polynomials of TPC-H Q1 / Q6 / Q19. Default cost mode (sift.agg_force = off).
-- Every query returns the same rows with sift.enable_agg on and off, serial and with workers; the plan checks are the ratchet of the SOTA planning phases.
\ir test/common/sql/agg/sota_base.sql

CREATE TABLE events (id int PRIMARY KEY, entity_id int NOT NULL, batch_id int NOT NULL, occurred_at timestamp NOT NULL, kind text NOT NULL, score float8,
	latency_ms int NOT NULL, weight numeric(8,3) NOT NULL, tag text, tenant_uuid uuid NOT NULL, user_uuid uuid NOT NULL, attrs jsonb NOT NULL);
INSERT INTO events SELECT i, i % 100 + 1, i / 50, timestamp '2024-01-01' + i * interval '17 minutes', CASE WHEN i % 41 = 0 THEN 'bad' ELSE 'k' || i % 4 END,
	(i * 7 % 1000) / 8.0, i * 29 % 500, (i * 11 % 997) / 7.0, CASE WHEN i % 6 <> 0 THEN 'tag' || i % 9 END, md5('t' || i % 5)::uuid, md5('u' || i % 70)::uuid,
	jsonb_build_object('seg', 's' || i % 3, 'n', CASE WHEN i % 41 = 0 THEN to_jsonb('not a number'::text) ELSE to_jsonb(i % 11) END)
FROM generate_series(1, 1500) i;
CREATE INDEX events_col ON events USING sift_col (id, entity_id, batch_id, occurred_at, kind, score, latency_ms, weight, tag, tenant_uuid, user_uuid, attrs);
DO $$ BEGIN
	EXECUTE (SELECT format('CREATE TABLE wide_hits (id int NOT NULL, %s) USING sift_table', string_agg(format('c%s int NOT NULL', c), ', ' ORDER BY c)) FROM generate_series(1, 63) c);
	EXECUTE (SELECT format('INSERT INTO wide_hits SELECT i, %s FROM generate_series(1, 800) i', string_agg(format('(i * %s) %% 97', c), ', ' ORDER BY c))
		FROM generate_series(1, 63) c);
END $$;
VACUUM (FREEZE, ANALYZE) events, wide_hits;

CREATE TEMP TABLE cases (id text PRIMARY KEY, q text NOT NULL);
INSERT INTO cases VALUES
	('S18a', $$SELECT lower(split_part(code, '0', 1)) AS k, CASE WHEN qty > 5 THEN 'big' ELSE 'small' END AS sz, count(*) FILTER (WHERE is_valid) AS valid,
		sum(amount) AS s FROM facts GROUP BY 1, 2 HAVING count(*) > 10$$),
	('S18b', $$SELECT city, count(*) AS n, count(DISTINCT entity_id) AS accounts FROM facts WHERE body LIKE '%alpha%' AND code NOT LIKE 'pre00%'
		GROUP BY city ORDER BY n DESC, city LIMIT 10$$),
	('S18c', $$SELECT regexp_replace(city, '^city(\d)\d*$', '\1') AS k, avg(length(body)) AS len, count(*) AS n FROM facts WHERE city IS NOT NULL
		GROUP BY 1 HAVING count(*) > 5$$),
	('S19a', $$SELECT t.segment, sum((e.attrs->>'n')::int) AS s, count(*) FILTER (WHERE (e.attrs->>'n')::int > 5) AS big FROM events e
		JOIN dim_accounts a ON a.id = e.entity_id JOIN dim_tiers t ON t.id = a.tier_id WHERE e.kind <> 'bad' GROUP BY 1$$),
	('S19b', $$SELECT kind, sum(CASE WHEN kind <> 'bad' AND (attrs->>'n')::int > 2 THEN weight ELSE 0 END) AS s, count(*) AS n FROM events GROUP BY 1$$),
	('S20', $$SELECT channel, tier, GROUPING(channel, tier) AS g, sum(amount) AS s, count(*) FILTER (WHERE is_refund) AS refunds,
		count(DISTINCT entity_id) AS accounts, rank() OVER (PARTITION BY GROUPING(channel, tier) ORDER BY sum(amount) DESC) AS r FROM facts GROUP BY ROLLUP (channel, tier)$$),
	('S21a', $$SELECT tenant_uuid, attrs->>'seg' AS seg, count(DISTINCT user_uuid) AS users, sum(weight) AS w FROM events GROUP BY 1, 2 HAVING count(*) > 2$$),
	('S21b', $$SELECT tenant_uuid, weight - weight % 10 AS bucket, sum(weight) / count(*) AS ratio FROM events GROUP BY 1, 2 ORDER BY ratio DESC, 1, 2 LIMIT 10 OFFSET 2$$),
	('S22', $$SELECT kind, percentile_cont(0.95) WITHIN GROUP (ORDER BY latency_ms) AS p95, stddev_samp(latency_ms) AS sd,
		array_agg(id ORDER BY id) FILTER (WHERE latency_ms > 490) AS slow FROM events GROUP BY kind$$),
	('S23a', $$SELECT c1 % 4 AS k, sum(c1) AS s1, sum(c2 + 1) AS s2, sum(c3 * 2) AS s3, sum(c10 - c11) AS s4, sum(c20 + c21 + c22) AS s5, sum(c30) AS s6, sum(c40) AS s7,
		sum(c50) AS s8, sum(c60 + c61 + c62 + c63) AS s9, count(*) AS n FROM wide_hits GROUP BY 1$$),
	('S23b', $$SELECT is_refund, status, sum(qty) AS q, sum(amount) AS base, sum(amount * (1 - discount)) AS disc, sum(amount * (1 - discount) * (1 + tax / 100)) AS charge,
		avg(qty) AS aq, avg(amount) AS aa, avg(discount) AS ad, count(*) AS n FROM facts WHERE occurred_at <= '2024-12-01' GROUP BY 1, 2$$),
	('S23c', $$SELECT sum(amount * discount) AS revenue FROM facts WHERE occurred_at >= '2024-01-01' AND occurred_at < '2025-01-01'
		AND discount BETWEEN 0.05 AND 0.07 AND qty < 6$$),
	('S23d', $$SELECT sum(f.amount * (1 - f.discount)) AS revenue FROM facts f JOIN dim_categories c ON c.id = f.category_id
		WHERE (c.brand = 'brand1' AND f.qty BETWEEN 1 AND 4 AND f.channel IN ('web', 'store'))
		OR (c.brand = 'brand2' AND f.qty BETWEEN 3 AND 7 AND f.channel = 'phone') OR (c.brand = 'brand3' AND f.qty >= 8)$$);

-- 1. exact parity, every query
SELECT id, nrows(q) AS n, parity(q), parity(q, true) AS forced FROM cases ORDER BY id;
-- S19b (SUM(CASE ... ELSE 0)) and S21b (ratio Top-K) with workers, and S21 / S22 under a small work_mem
SET max_parallel_workers_per_gather = 4;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT id, parity(q) AS parallel_parity FROM cases WHERE id IN ('S19b', 'S21b') ORDER BY id;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '128kB';
SELECT id, parity(q) AS spill_parity, parity(q, true) AS spill_forced FROM cases WHERE id IN ('S21a', 'S21b', 'S22') ORDER BY id;
RESET work_mem;

-- 2. plans
-- PHASE(Q3) EXPECT_PLAN: S18-S22 vectorized expressions (VOP_DICT_EVAL, lazy JSONB casts) and no parallel or spill cliff
-- PHASE(Q4) EXPECT_PLAN: S23 the 64-column card_shm entry
SELECT id, pushed(q) FROM cases ORDER BY id;

-- 3. diagnostics
SELECT id, why(q) FROM cases ORDER BY id;

DROP SCHEMA sota CASCADE;
RESET search_path;
DROP EXTENSION pg_sift_helpers;
