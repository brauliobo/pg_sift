-- SOTA S01-S06 (cost calibration): point lookups against the B-tree, selective and disjunctive ranges, correlated GROUP BY keys with extended statistics, the
-- time-sorted scope route, a sift_table scan with and without workers and generic plans over 64 partitions. Default cost mode (sift.agg_force = off). Every query
-- returns the same rows with sift.enable_agg on and off; the plan checks are the ratchet of the SOTA planning phases (-- PHASE(Qn) EXPECT_PLAN: the plan that phase locks).
\ir test/common/sql/agg/sota_base.sql

CREATE TEMP TABLE cases (id text PRIMARY KEY, q text NOT NULL);
INSERT INTO cases VALUES
	('S01a', $$SELECT count(*) AS n, sum(amount) AS s FROM facts WHERE entity_id = 42 AND occurred_at >= '2024-03-01' AND occurred_at < '2024-09-01'$$),
	('S01b', $$SELECT count(*) AS n, sum(f.amount) AS s FROM facts f JOIN scope_pairs p ON p.member_id = f.entity_id WHERE p.scope_key = 3$$),
	('S02a', $$SELECT channel, count(*) AS n, sum(amount) AS s, min(score) AS lo FROM facts WHERE (score BETWEEN 10 AND 20 OR amount < 5) AND code LIKE 'pre01%' GROUP BY channel$$),
	('S02b', $$SELECT tier, count(*) AS n, sum(qty) AS q FROM facts WHERE (discount >= 0.08 OR tax < 2.5) AND score > 50.5 GROUP BY tier$$),
	('S03', $$SELECT entity_id, prod_id, category_id, region_id, tier, count(*) AS n, sum(amount) AS s FROM facts GROUP BY 1, 2, 3, 4, 5$$),
	('S04a', $$SELECT date_trunc('month', f.occurred_at) AS m, count(*) AS n, sum(f.amount) AS s FROM facts f JOIN scope_pairs p ON p.member_id = f.entity_id
		WHERE p.scope_key = 2 AND f.occurred_at >= '2024-02-01' AND f.occurred_at < '2024-05-01' GROUP BY 1$$),
	('S04b', $$SELECT p.scope_key, count(*) AS n, sum(f.qty) AS q, max(f.occurred_at) AS last_at FROM facts f JOIN scope_pairs p ON p.member_id = f.entity_id
		WHERE p.scope_key IN (2, 10) GROUP BY 1$$),
	('S05', $$SELECT channel, tier, count(*) AS n, sum(amount) AS s, avg(latency_ms) AS a, count(DISTINCT entity_id) AS accounts FROM facts_tbl GROUP BY 1, 2$$),
	('S06', $$SELECT region_id, count(*) AS n, sum(amount) AS s FROM facts_part WHERE id = ANY ('{5,77,410,411,1203}') OR occurred_at >= '2024-12-20' GROUP BY 1$$);

-- 1. exact parity, every query
SELECT id, nrows(q) AS n, parity(q), parity(q, true) AS forced FROM cases ORDER BY id;

-- S05 with four workers
SET max_parallel_workers_per_gather = 4;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT id, parity(q) AS parallel_parity FROM cases WHERE id = 'S05';
RESET max_parallel_workers_per_gather;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;
SET max_parallel_workers_per_gather = 0;

-- S06 as a generic plan over the 64 partitions (= ANY ($1) and a range), and with keys no partition holds (parts_none)
CREATE FUNCTION prepared_parity(args text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE d bigint; stmt text := 'PREPARE s06(int[], timestamp) AS SELECT region_id, count(*) AS n, sum(amount) AS s FROM facts_part WHERE id = ANY ($1) OR occurred_at >= $2 GROUP BY 1';
BEGIN
	PERFORM set_config('plan_cache_mode', 'force_generic_plan', true);
	PERFORM sift_helpers.set_arm(false);
	EXECUTE stmt;
	EXECUTE format('CREATE TEMP TABLE r_off ON COMMIT DROP AS EXECUTE s06(%s)', args);
	EXECUTE 'DEALLOCATE s06';
	PERFORM sift_helpers.set_arm(true);
	EXECUTE stmt;
	EXECUTE format('CREATE TEMP TABLE r_on ON COMMIT DROP AS EXECUTE s06(%s)', args);
	EXECUTE 'DEALLOCATE s06';
	d := sift_helpers.table_diff('r_on', 'r_off');
	DROP TABLE r_on, r_off;
	RETURN CASE WHEN d = 0 THEN 'same' ELSE 'DIFF ' || d END;
END $$;
SELECT prepared_parity($$'{5,77,410,411,1203}', '2024-12-20'$$) AS s06_generic, prepared_parity($$'{9001,9002}', '2099-01-01'$$) AS s06_parts_none;

-- 2. plans and crossovers
-- PHASE(Q0) EXPECT_PLAN: S01a a five-row point lookup keeps the B-tree (normal plan); S01b the scope read of one key
SELECT id, pushed(q) FROM cases WHERE id IN ('S01a', 'S01b') ORDER BY id;
-- PHASE(Q0) EXPECT_PLAN: S03 pg_statistic_ext caps the estimate of the correlated groups (600 real groups of 2000 rows)
CREATE STATISTICS facts_keys (ndistinct, dependencies) ON entity_id, prod_id, category_id, region_id, tier FROM facts;
ANALYZE facts;
CREATE FUNCTION est_rows(q text) RETURNS numeric LANGUAGE plpgsql AS $$
DECLARE j json;
BEGIN
	EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
	RETURN (j -> 0 -> 'Plan' ->> 'Plan Rows')::numeric;
END $$;
SELECT id, est_rows(q) BETWEEN 300 AND 1200 AS groups_capped, parity(q) FROM cases WHERE id = 'S03';
-- PHASE(Q0) EXPECT_PLAN: S04 the time-sorted scope route (Scope Source) for one key and for two keys
SELECT id, pushed(q), sift_helpers.plan_text(q, true) ~ 'Scope Source' AS scope_route FROM cases WHERE id LIKE 'S04%' ORDER BY id;
-- PHASE(Q0) EXPECT_PLAN: S05 the sift_table scan is the pushdown; PHASE(Q3) EXPECT_PLAN: S05 Sift Aggregate with four workers
SELECT id, pushed(q) FROM cases WHERE id = 'S05';
-- PHASE(Q1) EXPECT_PLAN: S06 parts_none opens no partition
-- PHASE(Q4) EXPECT_PLAN: S02, S04, S06 priced from persisted sketches (KLL, HLL)

-- 3. diagnostics: the refusal slugs of the queries left on the normal plan
SELECT id, why(q) FROM cases WHERE NOT pushed(q) ORDER BY id;

DROP SCHEMA sota CASCADE;
RESET search_path;
DROP EXTENSION pg_sift_helpers;
