-- The semi join pushed into the scan of Sift Aggregate as an array of keys (EXISTS over one equality of two integer columns) is a join of one pair of columns: a second equality of the
-- subquery (another column of each side) stays with the join, whose rows the array does not decide. Every query is run with the node and without it (sift.enable_agg) and the two
-- answers are compared; the first word says they agree, the second whether the plan pushed the join into the scan.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;

CREATE TABLE fact (id int PRIMARY KEY, tenant_id int NOT NULL, country text NOT NULL, status text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO fact SELECT i, i % 10000, (ARRAY['br', 'us', 'de', 'jp'])[1 + i % 4], (ARRAY['open', 'paid', 'void'])[1 + i % 3] FROM generate_series(1, 20000) i;
CREATE INDEX fact_col ON fact USING sift_col (id, tenant_id, country, status);
CREATE TABLE dim (id int NOT NULL, country text NOT NULL, kind int NOT NULL);
INSERT INTO dim SELECT i, (ARRAY['br', 'us'])[1 + i % 2], i % 3 FROM generate_series(0, 49) i;
INSERT INTO dim SELECT i, 'de', 1 FROM generate_series(0, 9) i;
VACUUM (FREEZE, ANALYZE) fact;
ANALYZE dim;

CREATE FUNCTION answer(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE 'SELECT md5(string_agg(r::text, ''|'' ORDER BY r::text)) FROM (' || q || ') r' INTO r;
	RETURN r;
END $$;
CREATE FUNCTION same(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text; plan text := ''; l text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP plan := plan || l; END LOOP;
	a := answer(q);
	SET LOCAL sift.enable_agg = off;
	b := answer(q);
	RETURN (CASE WHEN a IS DISTINCT FROM b THEN 'DIFFERENT' ELSE 'same' END) || ' ' || (CASE WHEN plan LIKE '%Sift Join Key Aggregate%' THEN 'pushed' ELSE 'not pushed' END);
END $$;

SELECT q, same(q) FROM unnest(ARRAY[
	'SELECT status, count(*) FROM fact f WHERE EXISTS (SELECT 1 FROM dim d WHERE d.id = f.tenant_id) GROUP BY status',
	'SELECT status, count(*) FROM fact f WHERE EXISTS (SELECT 1 FROM dim d WHERE d.id = f.tenant_id AND d.country = f.country) GROUP BY status',
	'SELECT status, count(*) FROM fact f WHERE EXISTS (SELECT 1 FROM dim d WHERE d.id = f.tenant_id AND d.kind = 1) GROUP BY status',
	'SELECT status, count(*) FROM fact f WHERE f.tenant_id IN (SELECT d.id FROM dim d WHERE d.country = f.country) GROUP BY status',
	'SELECT status, count(*) FROM fact f WHERE NOT EXISTS (SELECT 1 FROM dim d WHERE d.id = f.tenant_id AND d.country = f.country) GROUP BY status'
]) q;

-- a fact so small that the normal plan is the cheaper one: sift.agg_force prices the pushed semi join as it does every scan of the aggregate
CREATE TABLE small_fact (id int PRIMARY KEY, tenant_id int NOT NULL, status text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO small_fact SELECT i, i % 50, (ARRAY['open', 'paid', 'void'])[1 + i % 3] FROM generate_series(1, 500) i;
CREATE INDEX small_fact_col ON small_fact USING sift_col (id, tenant_id, status);
VACUUM (FREEZE, ANALYZE) small_fact;
\set small_q 'SELECT status, count(*) FROM small_fact f WHERE f.tenant_id IN (SELECT d.id FROM dim d WHERE d.kind = 2) GROUP BY status'
SELECT same(:'small_q') AS normal_costs;
SET sift.agg_force = on;
SELECT same(:'small_q') AS forced;

\pset format unaligned
SET work_mem = '128kB';
SET hash_mem_multiplier = 2;
-- An expression on the dimension keeps the planner on the key push even when a full lookup would need multiple passes.
CREATE TEMP TABLE actual (status text, n bigint);
CREATE TEMP TABLE expected (LIKE actual);
CREATE FUNCTION check_keys(d int, u int) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	q text := 'SELECT status, count(*) FROM fact f WHERE EXISTS (SELECT 1 FROM dim d WHERE d.id = f.tenant_id AND d.kind % 2 = 1) GROUP BY status';
	p jsonb;
	fits boolean;
BEGIN
	SET LOCAL sift.enable_agg = on;
	PERFORM count(*) FROM sift._test_mem_highwater(true);
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS, WAL, FORMAT JSON) ' || q INTO p;
	p := p->0->'Plan';
	SELECT count(*) = 2 AND bool_and(begins = 1 AND checks > 0 AND peak > 0 AND peak <= budget AND budget = 131072)
	INTO fits FROM sift._test_mem_highwater() WHERE scope IN ('agg_lookup', 'agg_group');
	EXECUTE 'INSERT INTO actual ' || q;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	EXECUTE 'INSERT INTO expected ' || q;
	fits := p->>'Custom Plan Provider' = 'Sift Join Key Aggregate' AND (p->>'Actual Loops')::int = 1
		AND (p->>'Join Key Values Pushed')::int = u AND (p->>'Lookup Rows Read')::int = d
		AND (p#>>'{Plans,0,Actual Loops}')::int = 1 AND (p#>>'{Plans,0,Actual Rows}')::numeric = d
		AND CASE WHEN u = 0 THEN (p->>'Actual Rows')::numeric = 0 ELSE
			(p#>>'{Sift,Granules,Scanned}')::int = (SELECT sum(granules) FROM sift.parts('fact_col')) END
		AND (p->>'Temp Written Blocks')::int = 0 AND (p->>'Temp Read Blocks')::int = 0 AND (p->>'WAL Bytes')::int = 0
		AND fits AND NOT EXISTS ((TABLE actual EXCEPT ALL TABLE expected) UNION ALL (TABLE expected EXCEPT ALL TABLE actual));
	DELETE FROM actual;
	DELETE FROM expected;
	RETURN fits;
END $$;

SELECT 'TRUNCATE dim;', format('INSERT INTO dim SELECT i %% %s, ''aa'', 1 FROM generate_series(0, %s - 1) i;', u, d),
	'VACUUM (FREEZE, ANALYZE) dim;', format('SELECT check_keys(%s, %s);', d, u)
FROM (VALUES (512,512), (2048,2048), (4096,4096), (4097,4097), (8192,8192), (2048,512), (8192,512)) t(d,u) \gexec
ALTER TABLE fact ALTER COLUMN tenant_id DROP NOT NULL;
UPDATE fact SET tenant_id = CASE WHEN id = 1 THEN -524287 END WHERE id IN (1, 2);
VACUUM (FREEZE, ANALYZE) fact;
TRUNCATE dim;
INSERT INTO dim SELECT (i * 3571 % 8192 - 4096) * 524287, 'aa', 1 FROM generate_series(0,8191) i;
VACUUM (FREEZE, ANALYZE) dim;
SELECT check_keys(8192,8192);
ALTER TABLE dim ALTER COLUMN id DROP NOT NULL, ALTER COLUMN id TYPE bigint;
DELETE FROM dim WHERE id BETWEEN 0 AND 1572861;
INSERT INTO dim VALUES (NULL, 'aa', 1), (42, 'aa', 1), (-4294967295, 'aa', 1), (4294967298, 'aa', 1);
VACUUM pg_catalog.pg_depend;
VACUUM (FREEZE, ANALYZE) dim;
SELECT check_keys(8192,8191);
TRUNCATE dim;
SELECT check_keys(0,0);
DROP FUNCTION check_keys(int, int);
DROP TABLE actual, expected;
\pset format aligned
DROP EXTENSION pg_sift_test;
RESET work_mem;
RESET hash_mem_multiplier;
RESET sift.async_maintenance;
RESET sift.agg_force;

DROP TABLE fact, dim, small_fact;
DROP FUNCTION same(text);
DROP FUNCTION answer(text);
