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
-- Groups that do not fit hash memory are swept in bands of the month: each band holds whole months (the groups of Sift, and whether the heap gives the same rows)
SET client_min_messages = warning;
CREATE TABLE sh (k int, ts timestamp) WITH (autovacuum_enabled = false);
INSERT INTO sh SELECT g % 29, '2020-01-01'::timestamp + g * interval '1 hour' FROM generate_series(1, 50000) g;
CREATE TABLE sc (LIKE sh) WITH (autovacuum_enabled = false);
INSERT INTO sc SELECT * FROM sh;
CREATE INDEX sc_col ON sc USING sift_col (ts, k);
VACUUM ANALYZE sh, sc;
RESET client_min_messages;
SET sift.agg_force = on;
SET work_mem = '64kB';
SET max_parallel_workers_per_gather = 0;
SELECT sift_plan(q) AS sift, result_of('SELECT count(*) FROM (' || q || ') s') AS got, result_of(replace(q, 'sc', 'sh')) = result_of(q) AS same
FROM (VALUES ($q$SELECT date_trunc('month', ts) AS m, k, count(*) FROM sc GROUP BY 1, 2 ORDER BY 1, 2$q$)) AS v(q);
RESET ALL;
DROP TABLE sh, sc;
DROP TABLE mh, mt, mc;
DROP FUNCTION result_of(text), sift_plan(text);

-- PostgreSQL can evaluate the date arithmetic before the more expensive ANY predicates.
SET client_min_messages = warning;
CREATE TABLE date_offsets (ts date, n4 int) WITH (autovacuum_enabled = false);
INSERT INTO date_offsets
SELECT CASE WHEN i = 1 THEN date '5874897-12-31' ELSE date '2021-01-01' + i % 365 END,
       CASE WHEN i = 1 THEN 10 ELSE i % 5 - 2 END
FROM generate_series(1, 30000) i;
CREATE INDEX ON date_offsets USING sift_col (ts, n4);
VACUUM ANALYZE date_offsets;
\ir test/common/sql/agg/base.sql
\pset format unaligned
SELECT label, runq(q, false) AS pg, runq(q, true) AS sift FROM (VALUES
  ('date + integer', $$SELECT count(*) FROM date_offsets WHERE (ts + n4) > date '2020-01-01' AND n4 = ANY(ARRAY[0,0,0,0,0])$$),
  ('integer + date', $$SELECT count(*) FROM date_offsets WHERE (n4 + ts) > date '2020-01-01' AND n4 = ANY(ARRAY[0,0,0,0,0])$$),
  ('grouped', $$SELECT ts, count(*) FROM date_offsets WHERE (ts + n4) > date '2020-01-01' AND n4 = ANY(ARRAY[0,0,0,0,0]) GROUP BY ts$$)
) cases(label, q);
SELECT runq(q, true) = runq(q, false) AS same
FROM (VALUES ($$SELECT count(*) FROM date_offsets WHERE (ts + n4) > date '2020-01-01'
  AND n4 = ANY(ARRAY[1,1,1,1,1]) AND n4 = ANY(ARRAY[-1,-1,-1,-1,-1])$$)) contradictory(q);
DROP TABLE date_offsets;
DROP FUNCTION outcome(text, bool), runs_in_scan(text), runq(text, bool), pushed(text);
RESET client_min_messages;
\pset format aligned
