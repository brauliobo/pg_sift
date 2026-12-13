\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET enable_seqscan = off;
SET sift.agg_force = on;
SET work_mem = '64kB';
SET statement_timeout = '4s';

CREATE TABLE events (id int PRIMARY KEY, k1 int, k2 int, v int);
INSERT INTO events
SELECT i, CASE WHEN i % 97 = 0 THEN NULL ELSE i % 12000 END, i % 50, (i * 7) % 100
FROM generate_series(1, 24000) i;
CREATE INDEX events_ix ON events USING sift_col (id, k1, k2, v);
VACUUM (FREEZE, ANALYZE) events;

CREATE TABLE facts (k1 int, k2 int);
INSERT INTO facts
SELECT CASE WHEN i % 101 = 0 THEN NULL ELSE i % 12500 END, i % 50
FROM generate_series(1, 12000) i;
VACUUM (FREEZE, ANALYZE) facts;

CREATE FUNCTION pg_temp.same(q text, kb int) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE want text; got text;
BEGIN
	PERFORM set_config('work_mem', kb || 'kB', true);
	SET LOCAL enable_seqscan = on;
	SET LOCAL sift.enable_agg = off;
	want := sift_helpers.sorted_rows(q);
	SET LOCAL enable_seqscan = off;
	SET LOCAL sift.enable_agg = on;
	got := sift_helpers.sorted_rows(q);
	RETURN got IS NOT DISTINCT FROM want;
END $$;

CREATE FUNCTION pg_temp.plan_of(q text, kb int) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE doc jsonb;
BEGIN
	PERFORM set_config('work_mem', kb || 'kB', true);
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO doc;
	RETURN doc;
END $$;

CREATE TEMP TABLE items (k1 text PRIMARY KEY, k2 text);
INSERT INTO items VALUES
	('INNER', 'SELECT sp.k2, count(*) AS n, count(m.id) AS matched, sum(m.v) AS total FROM (SELECT k1, k2 FROM facts WHERE k1 * 1 = k1) sp JOIN (SELECT id, k1, sum(v) AS v FROM events GROUP BY id, k1 UNION ALL SELECT id, k1, sum(v * 2) AS v FROM events GROUP BY id, k1) m ON m.k1 = sp.k1 GROUP BY sp.k2'),
	('LEFT', 'SELECT sp.k2, count(*) AS n, count(m.id) AS matched, sum(m.v) AS total FROM (SELECT k1, k2 FROM facts WHERE k1 * 1 = k1) sp LEFT JOIN (SELECT id, k1, sum(v) AS v FROM events GROUP BY id, k1 UNION ALL SELECT id, k1, sum(v * 2) AS v FROM events GROUP BY id, k1) m ON m.k1 = sp.k1 GROUP BY sp.k2');

WITH plans AS MATERIALIZED (
    SELECT kb, k1, k2, pg_temp.plan_of(k2, kb) AS doc
    FROM items CROSS JOIN (VALUES (64), (128)) AS budgets(kb)
)
SELECT kb, k1,
       pg_temp.same(k2, kb) AS matching,
       doc #>> '{0,Plan,Custom Plan Provider}' = 'Sift Two-Level Aggregate' AS pushed,
       (doc #>> '{0,Plan,Temp Read Blocks}')::int < 2000
           AND (doc #>> '{0,Plan,Temp Written Blocks}')::int BETWEEN 1 AND 1999 AS bounded
FROM plans ORDER BY kb, k1;

-- an error of an aggregate while the cells of the arms meet the spilled spine: each statement gives back its spill and slots, so the twentieth fails as the first did
RESET statement_timeout;
CREATE FUNCTION pg_temp.errors_of(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE n int := 0;
BEGIN
	FOR i IN 1..20 LOOP
		BEGIN
			EXECUTE q;
		EXCEPTION WHEN division_by_zero THEN n := n + 1;
		END;
	END LOOP;
	RETURN n;
END $$;
SELECT k1, pg_temp.errors_of(replace(k2, 'sum(m.v)', 'sum(m.v / (sp.k2 - 49))')) AS errors FROM items ORDER BY k1;

DROP TABLE items, facts, events;
DROP EXTENSION pg_sift_helpers, pg_sift;
