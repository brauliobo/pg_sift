-- The bins of the option buckets in a scope summary (col/f2/cube/delta.c, agg/scope/keys.c): the cube of a key with dead rows keeps its bins exact whichever way the rows
-- come out (the subtraction of the gone rows, one granule's dead rows, a granule replaced alone, a level-1 node rebuilt), and the summary answers the forms of a bucket
-- count: count(CASE WHEN .. THEN c END), sum(CASE WHEN .. THEN 1 ELSE 0 END), which is NULL over no rows, and a key of no rows.
-- Every query runs with the node and without it (sift.enable_agg): the first word compares the answers, the second says the stored summary answered or the join did.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

-- S-01. The read-time delta of the dead rows of a synthetic table whose float measure has bins: every key's bins are those of its live rows
SELECT s AS seed, sift._test_scope_summary('delta', s) LIKE '%failures=0' AS bins_exact FROM generate_series(1, 3) s;

CREATE TABLE sg (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false);
INSERT INTO sg SELECT e, 1 + e % 4 FROM generate_series(1, 200) e;
CREATE TABLE sf (id int PRIMARY KEY, entity_id int NOT NULL, event_date timestamptz NOT NULL, m jsonb NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO sf SELECT i, 1 + (i * 37) % 200, timestamptz '2024-01-01 00:00:00+00' + (i % 120) * interval '1 day',
	CASE WHEN i % 13 = 0 THEN '{"b": 1}'::jsonb ELSE jsonb_build_object('a', (i % 21) * 0.5) END
FROM generate_series(1, 40000) i;
VACUUM (FREEZE, ANALYZE) sf, sg;
SET sift.test_limits = 'f2_granule_rows=256,rowbuf_rows=8000';
CREATE INDEX sf_col ON sf USING sift_col (id, entity_id, event_date, m) WITH (key_order = 'entity_id, event_date', paths = 'm.* float8',
	buckets = 'm.*: [6.0, 8.0]', scope = 'group_id: entity_id -> sg(entity_id, group_id)', track_changes = 'ctid');
VACUUM sf;
RESET sift.test_limits;

CREATE FUNCTION answer(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE r jsonb;
BEGIN
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO r;
	RETURN r;
END $$;
CREATE FUNCTION stored(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb; p jsonb;
BEGIN
	SET LOCAL sift.enable_agg = on;
	a := answer(q);
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO p;
	SET LOCAL sift.enable_agg = off;
	b := answer(q);
	RETURN (CASE WHEN a IS DISTINCT FROM b THEN 'DIFFERENT' ELSE 'same' END) || ' ' ||
		(CASE WHEN jsonb_path_exists(p, '$.**."Scope Source" ? (@ == "Stored summary")') THEN 'stored' ELSE 'join' END);
END $$;

CREATE TABLE forms (n int, label text, q text);
INSERT INTO forms VALUES
  (1, 'bins',            $q$SELECT count(*), count(*) FILTER (WHERE (f.m->>'a')::float8 >= 8.0), count(*) FILTER (WHERE (f.m->>'a')::float8 < 6.0), count(*) FILTER (WHERE (f.m->>'a')::float8 = 6.0), count(*) FILTER (WHERE (f.m->>'a')::float8 IS NULL) FROM sf f JOIN sg g ON g.entity_id = f.entity_id WHERE g.group_id = $K$q$),
  (2, 'count of a case', $q$SELECT count(CASE WHEN (f.m->>'a')::float8 >= 8.0 THEN 1 END), count(CASE WHEN (f.m->>'a')::float8 <= 6.0 OR (f.m->>'a')::float8 IS NULL THEN 'x' END) FROM sf f JOIN sg g ON g.entity_id = f.entity_id WHERE g.group_id = $K$q$),
  (3, 'sum of a case',   $q$SELECT sum(CASE WHEN (f.m->>'a')::float8 < 6.0 THEN 1 ELSE 0 END), sum(CASE WHEN (f.m->>'a')::float8 IS NULL THEN 1 ELSE 0 END) FROM sf f JOIN sg g ON g.entity_id = f.entity_id WHERE g.group_id = $K$q$),
  (4, 'between cuts',    $q$SELECT count(*) FILTER (WHERE (f.m->>'a')::float8 >= 7.0) FROM sf f JOIN sg g ON g.entity_id = f.entity_id WHERE g.group_id = $K$q$),
  (5, 'other sum',       $q$SELECT sum(CASE WHEN (f.m->>'a')::float8 < 6.0 THEN 2 ELSE 0 END) FROM sf f JOIN sg g ON g.entity_id = f.entity_id WHERE g.group_id = $K$q$),
  (6, 'count of a null', $q$SELECT count(CASE WHEN (f.m->>'a')::float8 < 6.0 THEN NULL END) FROM sf f JOIN sg g ON g.entity_id = f.entity_id WHERE g.group_id = $K$q$),
  -- a predicate the summary cannot answer (no cut, a fact column) runs the scan of the scope, which reads the columns of the CASE; one on a member column runs the join
  (7, 'case off the bins', $q$SELECT count(CASE WHEN (f.m->>'a')::float8 >= 7.0 THEN 1 END), count(CASE WHEN f.id % 3 = 0 THEN 'x' END), sum(CASE WHEN f.event_date > '2024-02-01' THEN 1 ELSE 0 END) FROM sf f JOIN sg g ON g.entity_id = f.entity_id WHERE g.group_id = $K$q$),
  (8, 'case in a having', $q$SELECT count(*) FROM sf f JOIN sg g ON g.entity_id = f.entity_id WHERE g.group_id = $K HAVING count(CASE WHEN f.id % 3 = 0 THEN 1 END) > 0$q$),
  (9, 'case on a member', $q$SELECT count(CASE WHEN g.entity_id > 50 THEN 1 END) FROM sf f JOIN sg g ON g.entity_id = f.entity_id WHERE g.group_id = $K$q$);

-- S-02. Every form on a key of rows and on a key of none (no member of the scope holds 9)
SELECT k, n, label, stored(replace(q, '$K', k::text)) AS outcome FROM forms, (VALUES (2), (9)) v(k) ORDER BY k, n;

-- S-02b. The CASE over fact columns alone is read by the scan of the scope, its target list the CASE columns; the CASE over a member column is not
CREATE FUNCTION scope_scan(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) ' || q INTO p;
	RETURN jsonb_path_exists(p, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Scan")');
END $$;
SELECT n, scope_scan(replace(q, '$K', '2')) AS scope_scan FROM forms WHERE n IN (7, 9) ORDER BY n;

-- S-03. Dead rows: a few in many granules, granules past 5% of their rows, more than a share can hold, and the rows of the least and greatest values
DELETE FROM sf WHERE id % 97 = 0;
SELECT 'few' AS dead, n, stored(replace(q, '$K', '2')) AS outcome FROM forms WHERE n IN (1, 2, 3) ORDER BY n;
DELETE FROM sf WHERE id BETWEEN 1000 AND 3000;
SELECT 'heavy' AS dead, n, stored(replace(q, '$K', '2')) AS outcome FROM forms WHERE n IN (1, 2, 3) ORDER BY n;
DELETE FROM sf WHERE id % 3 = 0;
SELECT 'many' AS dead, n, stored(replace(q, '$K', '2')) AS outcome FROM forms WHERE n IN (1, 2, 3) ORDER BY n;
DELETE FROM sf WHERE (m->>'a')::float8 IN (0, 10);
SELECT 'extremes' AS dead, n, stored(replace(q, '$K', '2')) AS outcome FROM forms WHERE n IN (1, 2, 3) ORDER BY n;

DROP TABLE forms, sf, sg;
DROP FUNCTION stored(text), answer(text), scope_scan(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
