-- Query shapes the aggregate pushdown meets in reports, each with the rows of the normal plan: prepared statements with a parameter in a range and in a LIMIT (custom and generic
-- plans), DISTINCT ON, GROUPING SETS, ROLLUP and CUBE, date_trunc of a timestamptz in UTC, IS DISTINCT FROM, COALESCE and NULLIF, COUNT(DISTINCT) with a FILTER, the conditions of
-- two columns that never hold together (anti-correlated), and the joins under a small hash memory.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET TimeZone = 'UTC';
-- Format 2: the plans are those of its statistics (a Format 1 index keeps no joint selectivity of anti-correlated conditions)
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE sp_facts (id int NOT NULL, kind int NOT NULL, a int NOT NULL, b int NOT NULL, amount numeric(10,2) NOT NULL, note int, ts timestamptz NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO sp_facts SELECT i, i % 7, i % 100, 99 - i % 100, (i % 1000) / 10.0, CASE WHEN i % 11 <> 0 THEN i % 13 END,
	timestamptz '2025-01-01 00:00:00+00' + (i % 4000) * interval '37 minutes' FROM generate_series(1, 40000) i;
CREATE INDEX sp_facts_col ON sp_facts USING sift_col (id, kind, a, b, amount, note, ts);
CREATE TABLE sp_dims (kind int PRIMARY KEY, name text NOT NULL);
INSERT INTO sp_dims SELECT k, 'kind_' || k FROM generate_series(0, 6) k;
VACUUM (FREEZE, ANALYZE) sp_facts, sp_dims;

CREATE TABLE sp_queries (name text, q text);
INSERT INTO sp_queries VALUES
	('distinct on', 'SELECT DISTINCT ON (kind) kind, id, amount FROM sp_facts ORDER BY kind, amount DESC, id'),
	('grouping sets', 'SELECT kind, a % 3 AS m, count(*), sum(amount) AS amount FROM sp_facts GROUP BY GROUPING SETS ((kind), (a % 3), ())'),
	('rollup', 'SELECT kind, a % 3 AS m, count(*) FROM sp_facts GROUP BY ROLLUP (kind, a % 3)'),
	('cube', 'SELECT kind, a % 3 AS m, count(*) FROM sp_facts GROUP BY CUBE (kind, a % 3)'),
	('date_trunc utc', $q$SELECT date_trunc('day', ts, 'UTC') AS d, count(*) FROM sp_facts GROUP BY 1$q$),
	('date_trunc week', $q$SELECT date_trunc('week', ts) AS w, sum(amount) AS amount FROM sp_facts GROUP BY 1$q$),
	('extract dow', $q$SELECT extract(dow FROM ts) AS dow, count(*) FROM sp_facts GROUP BY 1$q$),
	('is distinct from', 'SELECT kind, count(*) FROM sp_facts WHERE note IS DISTINCT FROM 3 GROUP BY kind'),
	('coalesce nullif', 'SELECT coalesce(note, -1) AS n, count(*), sum(nullif(kind, 0)) AS kinds FROM sp_facts GROUP BY 1'),
	('count distinct filter', 'SELECT kind, count(DISTINCT a) FILTER (WHERE b > 50) AS a_high, count(DISTINCT note) AS notes FROM sp_facts GROUP BY kind'),
	('anti-correlated', 'SELECT kind, count(*) FROM sp_facts WHERE a < 10 AND b < 10 GROUP BY kind'),
	('anti-correlated overlap', 'SELECT kind, count(*) FROM sp_facts WHERE a < 60 AND b < 60 GROUP BY kind'),
	('join', 'SELECT d.name, count(*), sum(f.amount) AS amount FROM sp_facts f JOIN sp_dims d USING (kind) GROUP BY d.name'),
	('join having', 'SELECT d.name, count(*) FROM sp_facts f JOIN sp_dims d USING (kind) GROUP BY d.name HAVING count(*) > 5714');

-- S-01. Every shape gives the rows of the normal plan, through the plan the pushdown makes of it
SELECT name, sift_helpers.plan_label(q) AS plan, sift_helpers.agg_check(q) AS differences FROM sp_queries ORDER BY name;

-- S-02. The same under a small hash memory, and with more of it
BEGIN;
SET LOCAL work_mem = '64kB';
SELECT name, sift_helpers.agg_check(q) AS differences FROM sp_queries ORDER BY name;
SET LOCAL hash_mem_multiplier = 8;
SELECT name, sift_helpers.agg_check(q) AS differences FROM sp_queries ORDER BY name;
COMMIT;

-- S-03. A prepared statement with a numeric bound and a LIMIT, in its custom plans and in its generic plan: the rows of the normal plan
CREATE TABLE sp_runs (mode text, agg bool, kind int, n bigint);
CREATE FUNCTION run_prepared(mode text) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('plan_cache_mode', mode, true);
	FOR i IN 0..1 LOOP
		PERFORM set_config('sift.enable_agg', CASE WHEN i = 0 THEN 'off' ELSE 'on' END, true);
		EXECUTE 'INSERT INTO sp_runs SELECT $1, $2, kind, n FROM (SELECT kind, count(*) AS n FROM sp_facts WHERE amount >= $3 GROUP BY kind ORDER BY n DESC, kind LIMIT $4) s'
			USING mode, i = 1, 42.5::numeric, 3;
	END LOOP;
END $$;
BEGIN;
SELECT run_prepared('force_custom_plan');
SELECT run_prepared('force_generic_plan');
COMMIT;
SELECT mode, count(*) AS result_rows, count(*) FILTER (WHERE NOT EXISTS (SELECT FROM sp_runs o WHERE NOT o.agg AND o.mode = r.mode AND o.kind = r.kind AND o.n = r.n)) AS differences
FROM sp_runs r WHERE agg GROUP BY mode ORDER BY mode;

PREPARE sp_top(numeric, int) AS SELECT kind, count(*) AS n FROM sp_facts WHERE amount >= $1 GROUP BY kind ORDER BY n DESC, kind LIMIT $2;
EXECUTE sp_top(42.5, 3);
EXECUTE sp_top(99.0, 2);
DEALLOCATE sp_top;

DROP FUNCTION run_prepared(text);
DROP TABLE sp_runs, sp_queries, sp_facts, sp_dims;
DROP EXTENSION pg_sift_helpers;
