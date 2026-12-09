-- A shared CTE of the fact table that up to CTE_MAX_COPIES (32) single-level aggregate branches read is planned inline (agg/plan/cte.c): each branch is an aggregate scan of the index, not a
-- CTE Scan of one shared copy. The body joins a VALUES list of periods, which keeps it out of the scope-key CTEs; thirty-three readers stay one shared copy.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
-- Keep the written join order to isolate CTE inlining.
SET join_collapse_limit = 1;
CREATE TABLE facts (id int PRIMARY KEY, tenant_id int NOT NULL, created_at date NOT NULL, counter_a int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT g, 1 + g % 20, date '2025-01-01' + g % 300, g % 97 FROM generate_series(1, 20000) g;
CREATE INDEX facts_col ON facts USING sift_col (id, tenant_id, created_at, counter_a);
VACUUM (FREEZE, ANALYZE) facts;

-- readers branches of base, each an aggregate grouped by tenant and period, joined on both
CREATE FUNCTION fact_query(readers int) RETURNS text LANGUAGE sql AS $$
	SELECT format($q$WITH periods AS (SELECT * FROM (VALUES ('cur', daterange('2025-03-01', '2025-12-31', '[]')), ('prev', daterange('2025-01-01', '2025-02-28', '[]'))) p(period, range)),
	  base AS (SELECT f.*, p.period FROM facts f JOIN periods p ON f.created_at <@ p.range),
	  %s
	SELECT r1.tenant_id, r1.period, %s FROM r1 %s$q$,
	  string_agg(format('r%s AS (SELECT tenant_id, period, %s AS v FROM base GROUP BY tenant_id, period)', i,
	                    (ARRAY['count(*)', 'sum(counter_a)', 'max(counter_a)', 'min(counter_a)', 'count(DISTINCT counter_a)'])[1 + (i - 1) % 5]), ', ' ORDER BY i),
	  string_agg(format('r%s.v AS v%s', i, i), ', ' ORDER BY i),
	  string_agg(CASE WHEN i > 1 THEN format('JOIN r%s USING (tenant_id, period)', i) END, ' ' ORDER BY i))
	FROM generate_series(1, readers) i
$$;

CREATE FUNCTION fact_union_query(readers int) RETURNS text LANGUAGE sql AS $$
	SELECT format($q$WITH periods AS (SELECT * FROM (VALUES ('cur', daterange('2025-03-01', '2025-12-31', '[]')), ('prev', daterange('2025-01-01', '2025-02-28', '[]'))) p(period, range)),
	  base AS (SELECT f.*, p.period FROM facts f JOIN periods p ON f.created_at <@ p.range)
	%s$q$,
	  string_agg(format('SELECT %s AS b, tenant_id, period, %s::bigint AS v FROM base GROUP BY tenant_id, period', i,
	                    (ARRAY['count(*)', 'sum(counter_a)', 'max(counter_a)', 'min(counter_a)', 'count(DISTINCT counter_a)'])[1 + (i - 1) % 5]), ' UNION ALL ' ORDER BY i))
	FROM generate_series(1, readers) i
$$;

CREATE FUNCTION plan_nodes(q text) RETURNS TABLE (agg_scans int, cte_scans int) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	agg_scans := 0; cte_scans := 0;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		agg_scans := agg_scans + (l ~ 'Custom Scan \(Sift Aggregate\)')::int;
		cte_scans := cte_scans + (l ~ 'CTE Scan on base')::int;
	END LOOP;
	RETURN NEXT;
END $$;

SELECT readers, n.*, sift_helpers.agg_differences_min_10_rows(fact_query(readers)) AS differences
FROM unnest(ARRAY[4, 5, 8, 9]) readers, plan_nodes(fact_query(readers)) n;
SELECT readers, n.*, sift_helpers.agg_differences_min_10_rows(fact_union_query(readers)) AS differences
FROM unnest(ARRAY[16, 32, 33]) readers, plan_nodes(fact_union_query(readers)) n;
DROP TABLE facts;
DROP FUNCTION plan_nodes(text), fact_union_query(int), fact_query(int);
DROP EXTENSION pg_sift_helpers;
