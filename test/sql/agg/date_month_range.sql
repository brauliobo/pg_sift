-- date_trunc('month') of a timestamp in the first days PostgreSQL holds (4714-11-24 BC .. 4714-11-30 BC) is a month that starts before them: the key raises timestamp out of range
-- as PostgreSQL does, for a sift_table, a Format 1 index and a parallel scan, also where the key is never printed. Each row prints the result of Sift and of the heap.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE mh (id int, ts timestamp) WITH (autovacuum_enabled = false);
INSERT INTO mh SELECT g, '2020-01-01'::timestamp + g * interval '1 hour' FROM generate_series(1, 20000) g;
INSERT INTO mh VALUES (0, '4714-11-25 00:00:00 BC');
CREATE TABLE mt (LIKE mh) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO mt SELECT * FROM mh;
CREATE TABLE mc (LIKE mh) WITH (autovacuum_enabled = false);
INSERT INTO mc SELECT * FROM mh;
CREATE INDEX mc_col ON mc USING sift_col (ts, id);
ANALYZE mh, mt, mc;
RESET client_min_messages;
CREATE FUNCTION result_of(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE 'SELECT string_agg(x::text, '';'') FROM (' || q || ') x' INTO r;
	RETURN r;
EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE || ' ' || SQLERRM;
END $$;
CREATE FUNCTION sift_plan(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE line text; n int := 0;
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (COSTS off) ' || q LOOP n := n + (line ~ 'Sift Aggregate')::int; END LOOP;
	RETURN n > 0;
END $$;
SET sift.agg_force = on;
SELECT t, sift_plan(replace(q, ' T ', ' ' || t || ' ')) AS sift, result_of(replace(q, ' T ', ' ' || t || ' ')) AS got, result_of(replace(q, ' T ', ' mh ')) AS heap
FROM (VALUES ('mt'), ('mc')) AS r(t),
	(VALUES ($q$SELECT count(*) AS c FROM T GROUP BY date_trunc('month', ts) ORDER BY c LIMIT 1$q$),
		($q$SELECT date_trunc('month', ts) AS m, count(*) FROM T GROUP BY 1 ORDER BY 1 LIMIT 1$q$),
		($q$SELECT count(*) AS c FROM T WHERE id > 0 GROUP BY date_trunc('month', ts) ORDER BY c LIMIT 1$q$)) AS v(q)
ORDER BY t DESC, q;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT result_of($q$SELECT count(*) AS c FROM mt GROUP BY date_trunc('month', ts) ORDER BY c LIMIT 1$q$) AS parallel;
RESET ALL;
DROP TABLE mh, mt, mc;
DROP FUNCTION result_of(text), sift_plan(text);
