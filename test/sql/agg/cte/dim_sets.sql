-- Small dimension CTEs in the shapes of analytics statements: a UNION ALL of two sets of entities, each tagged with its set, and a dimension joined to the one the facts reference
-- (parent.label_a), grouped with a VALUES list of periods and GROUPING SETS. Each is one Sift Aggregate with the dimensions as lookups, and the rows are the normal plan's.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE dim_b (id int PRIMARY KEY, label_a text NOT NULL);
INSERT INTO dim_b SELECT g, 'parent_' || g FROM generate_series(0, 2) g;
CREATE TABLE dim_a (id int PRIMARY KEY, label_a text NOT NULL, parent_id int NOT NULL);
INSERT INTO dim_a SELECT g, 'label_' || (g % 5), g % 3 FROM generate_series(1, 40) g;
CREATE TABLE facts (id int PRIMARY KEY, dim_a_id int NOT NULL, created_at date NOT NULL, metrics jsonb) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT g, 1 + g % 40, date '2025-01-01' + g % 300,
  CASE WHEN g % 23 = 0 THEN NULL ELSE jsonb_build_object('overall', (g * 7 % 500) / 10.0) END
FROM generate_series(1, 30000) g;
CREATE INDEX facts_col ON facts USING sift_col (id, dim_a_id, created_at, metrics) WITH (paths = 'metrics.* float8');
VACUUM (FREEZE, ANALYZE) facts;
ANALYZE dim_a, dim_b;

CREATE FUNCTION checked(q text, OUT sift_aggregate bool, OUT cte_scans int, OUT differences bigint) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	sift_aggregate := false; cte_scans := 0;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		sift_aggregate := sift_aggregate OR l ~ 'Custom Scan \(Sift Aggregate\)';
		cte_scans := cte_scans + (l ~ 'CTE Scan')::int;
	END LOOP;
	differences := sift_helpers.agg_differences_min_10_rows(q);
END $$;

-- the sets of entities as a UNION ALL CTE: grouped by set, by set and period, and read twice (once as a join, once as an IN list)
SELECT 'union sets' AS shape, * FROM checked($q$
	WITH base_entities AS (SELECT id, 'base' AS set FROM dim_a WHERE label_a = 'label_1'),
	     comp_entities AS (SELECT id, 'comp' AS set FROM dim_a WHERE label_a <> 'label_1'),
	     entities AS (SELECT * FROM base_entities UNION ALL SELECT * FROM comp_entities)
	SELECT e.set, f.dim_a_id, count(*), round(avg((f.metrics->>'overall')::float8)::numeric, 6)
	FROM facts f JOIN entities e ON e.id = f.dim_a_id WHERE f.created_at >= date '2025-02-01' GROUP BY 1, 2$q$);
SELECT 'union sets, periods' AS shape, * FROM checked($q$
	WITH periods(period, lo, hi) AS (VALUES ('cur', date '2025-06-01', date '2025-10-27'), ('prev', date '2025-01-01', date '2025-05-31')),
	     base_entities AS (SELECT id, 'base' AS set FROM dim_a WHERE label_a = 'label_1'),
	     comp_entities AS (SELECT id, 'comp' AS set FROM dim_a WHERE label_a <> 'label_1'),
	     entities AS (SELECT * FROM base_entities UNION ALL SELECT * FROM comp_entities)
	SELECT e.set, p.period, f.dim_a_id, count(*), round(avg((f.metrics->>'overall')::float8)::numeric, 6)
	FROM facts f JOIN entities e ON e.id = f.dim_a_id JOIN periods p ON f.created_at BETWEEN p.lo AND p.hi
	GROUP BY GROUPING SETS ((e.set, p.period, f.dim_a_id), (e.set))$q$);
SELECT 'union sets, read twice' AS shape, * FROM checked($q$
	WITH base_entities AS (SELECT id, 'base' AS set FROM dim_a WHERE label_a = 'label_1'),
	     comp_entities AS (SELECT id, 'comp' AS set FROM dim_a WHERE label_a = 'label_2'),
	     entities AS (SELECT * FROM base_entities UNION ALL SELECT * FROM comp_entities)
	SELECT e.set, f.dim_a_id, count(*) FROM facts f JOIN entities e ON e.id = f.dim_a_id GROUP BY 1, 2
	UNION ALL SELECT 'all', f.dim_a_id, count(*) FROM facts f WHERE f.dim_a_id IN (SELECT id FROM entities) GROUP BY 2$q$);

-- the label of the dimension and of its parent, with the periods of a VALUES list and GROUPING SETS
SELECT 'joined dimension' AS shape, * FROM checked($q$
	WITH periods(period, lo, hi) AS (VALUES ('cur', date '2025-06-01', date '2025-10-27'), ('prev', date '2025-01-01', date '2025-05-31'))
	SELECT p.period, d.label_a, count(*), round(avg((f.metrics->>'overall')::float8)::numeric, 6)
	FROM facts f JOIN periods p ON f.created_at BETWEEN p.lo AND p.hi JOIN dim_a d ON d.id = f.dim_a_id
	GROUP BY GROUPING SETS ((p.period, d.label_a), (p.period))$q$);
SELECT 'parent dimension' AS shape, * FROM checked($q$
	SELECT p.period, parent.label_a AS parent_label, d.label_a, count(*), round(avg((f.metrics->>'overall')::float8)::numeric, 6)
	FROM facts f JOIN (VALUES ('cur', daterange('2025-06-01', '2025-10-27', '[]')), ('prev', daterange('2025-01-01', '2025-05-31', '[]'))) p(period, r) ON f.created_at <@ p.r
	JOIN dim_a d ON d.id = f.dim_a_id JOIN dim_b parent ON parent.id = d.parent_id
	GROUP BY GROUPING SETS ((p.period, parent.label_a), (p.period, d.label_a), (p.period))$q$);
DROP TABLE facts, dim_a, dim_b;
DROP FUNCTION checked(text);
DROP EXTENSION pg_sift_helpers;
