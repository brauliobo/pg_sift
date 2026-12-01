-- The plan the planner picks on its own costs when the zones of the units decide what the scan reads: the units a query's constants leave
-- are counted on the real min and max of the units of the index (the parent and the ts of a row both grow with it, so a window on
-- either leaves a share of the units, and two windows that meet in other rows leave about none). Every statement is also run with
-- sift.enable_agg = off: the rows must be the same.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE zc_facts (id int PRIMARY KEY, parent_id int NOT NULL, ts date NOT NULL, deleted_at timestamptz, payload jsonb) WITH (autovacuum_enabled = false);
INSERT INTO zc_facts SELECT i, 1 + (i - 1) / 84, date '2024-01-01' + (i - 1) / 50, CASE WHEN i % 29 = 0 THEN now() END,
	('{"a": ' || (1 + i % 10) || ', "b": ' || (1 + (i * 7) % 10) || ', "c": ' || (1 + (i * 3) % 10) || '}')::jsonb FROM generate_series(1, 40000) i;
CREATE INDEX zc_facts_parent ON zc_facts (parent_id, ts);
CREATE INDEX zc_facts_col ON zc_facts USING sift_col (id, parent_id, ts, deleted_at, payload) WITH (paths = 'payload.* float8');
VACUUM (FREEZE, ANALYZE) zc_facts;

CREATE FUNCTION query_of(scope text) RETURNS text LANGUAGE sql AS $$ SELECT format($f$
SELECT e.key, count(DISTINCT r.id) AS ids, round(avg(e.value::float8)::numeric, 6) AS score
FROM zc_facts r JOIN LATERAL jsonb_each(r.payload) e ON true WHERE r.deleted_at IS NULL AND %s GROUP BY 1 ORDER BY 1$f$, scope) $$;

CREATE FUNCTION plan_of(q text, OUT plan text, OUT cost numeric) LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
	plan := CASE WHEN j::text ~ '"Custom Plan Provider": "Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)"' THEN 'SiftAgg' ELSE 'normal' END;
	cost := (j -> 0 -> 'Plan' ->> 'Total Cost')::numeric;
END $$;

CREATE FUNCTION same(q text) RETURNS TABLE (plan text, result_rows bigint, vs_normal_plan bigint) LANGUAGE plpgsql AS $$
BEGIN
	plan := (plan_of(q)).plan;
	EXECUTE format('CREATE TEMP TABLE r_on ON COMMIT DROP AS %s', q);
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('CREATE TEMP TABLE r_off ON COMMIT DROP AS %s', q);
	RESET sift.enable_agg;
	result_rows := (SELECT count(*) FROM r_on);
	vs_normal_plan := (SELECT count(*) FROM ((TABLE r_on EXCEPT TABLE r_off) UNION ALL (TABLE r_off EXCEPT TABLE r_on)) d);
	DROP TABLE r_on, r_off;
	RETURN NEXT;
END $$;

-- the whole table: the scan
SELECT * FROM same(query_of('true'));
-- a window of the parents and a window of the dates: the scan, reading the units of the window
SELECT * FROM same(query_of('r.parent_id BETWEEN 100 AND 400'));
SELECT * FROM same(query_of('r.ts >= date ''2025-01-01'''));
-- both windows: the units of the parents are not those of the dates, so the scan reads about none (the cost counts the units both leave)
SELECT * FROM same(query_of('r.parent_id <= 100 AND r.ts >= date ''2025-01-01'''));
-- a few hundred rows of one parent: the btree plan reads them
SELECT * FROM same(query_of('r.parent_id = 7 AND r.id < 1800'));
-- a short list of parents: the scan decodes only the elements of their 750 rows in the units whose zone holds one of them (1.8 ms, the btree plan 3.3 ms)
SELECT * FROM same(query_of('r.parent_id IN (3, 200, 470)'));

-- the zones decide the price: the windows that meet in no unit cost 30% less than either alone (the start of the scan is the rest: its rows count in the units of the normal plan), the list of three parents 30% less than the window
SELECT (plan_of(query_of('r.parent_id <= 100 AND r.ts >= date ''2025-01-01'''))).cost < (plan_of(query_of('r.ts >= date ''2025-01-01'''))).cost * 0.7 AS meeting_windows_cheaper,
       (plan_of(query_of('r.parent_id IN (3, 200, 470)'))).cost < (plan_of(query_of('r.parent_id BETWEEN 100 AND 400'))).cost * 0.7 AS list_cheaper_than_window,
       (plan_of(query_of('r.ts >= date ''2025-01-01'''))).cost < (plan_of(query_of('true'))).cost AS window_cheaper_than_table;

DROP FUNCTION query_of(text), plan_of(text), same(text);
DROP TABLE zc_facts;
DROP EXTENSION pg_sift;
