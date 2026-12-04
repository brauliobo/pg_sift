-- A dimension a statement keeps (agg/dim_cache.c) is the table of one join shape and of the rows the journal vouches for: a RIGHT join marks the rows of its own statement only, a
-- condition of the pairs (ON) is part of the shape, a row of a NULL unique key that a statement ends invalidates the table, and an index-only scan of the dimension names its columns
-- by the table's. Every answer is the heap's (sift.enable_agg = off).
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE FUNCTION answer(sql text, scan bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text; BEGIN
	PERFORM set_config('sift.enable_agg', scan::text, true);
	EXECUTE 'CREATE TEMP TABLE got ON COMMIT DROP AS ' || sql;
	SELECT string_agg(t::text, ';' ORDER BY t::text) INTO r FROM got t;
	DROP TABLE got;
	RETURN r;
END $$;
CREATE FUNCTION plan(sql text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; r text := ''; BEGIN
	PERFORM set_config('sift.enable_agg', 'true', true);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || sql LOOP
		r := r || l || E'\n';
	END LOOP;
	RETURN r;
END $$;
CREATE FUNCTION kept(sql text) RETURNS text LANGUAGE sql AS $$ SELECT coalesce(substring(plan(sql) FROM 'Lookup Cache: ([^\n]*)'), 'none') $$;

CREATE TABLE dim_a (id int PRIMARY KEY, set_id int NOT NULL, counter_a int) WITH (autovacuum_enabled = false);
INSERT INTO dim_a SELECT i, i % 40, i % 7 FROM generate_series(0, 199) i;
CREATE TABLE facts (id int PRIMARY KEY, dim_a_id int, set_id int, status int, counter_b int) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, i % 150, i % 60, CASE WHEN i % 150 < 75 THEN 1 ELSE 2 END, i % 11 FROM generate_series(1, 3000) i;
CREATE INDEX dim_a_col ON dim_a USING sift_col (id, set_id, counter_a);
CREATE INDEX facts_col ON facts USING sift_col (id, dim_a_id, set_id, status, counter_b) WITH (connect = 'dim_a_id -> dim_a(id)');
VACUUM (FREEZE, ANALYZE) dim_a, facts;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;

-- a RIGHT join of a kept dimension: the second statement finds the table the first kept, and its rows no fact row of its own matched come out
SELECT status, kept(q) AS cache, answer(q, true) = answer(q, false) AS same
FROM (VALUES (1), (2), (1)) v(status),
	LATERAL (SELECT format('SELECT d.id, count(f.id) FROM facts f RIGHT JOIN dim_a d ON f.dim_a_id = d.id AND f.status = %s GROUP BY 1', status) AS q) x;

-- a LEFT join whose pairs a condition decides, then the same join without it: the second does not take the table of the first
SELECT n, answer(q, true) = answer(q, false) AS same
FROM (VALUES (1, 'SELECT count(*), sum(d.counter_a) FROM facts f LEFT JOIN dim_a d ON f.set_id = d.set_id AND f.counter_b > d.counter_a'),
			 (2, 'SELECT count(*), sum(d.counter_a) FROM facts f LEFT JOIN dim_a d ON f.set_id = d.set_id'),
			 (3, 'SELECT count(*), sum(d.counter_a) FROM facts f LEFT JOIN dim_a d ON f.set_id = d.set_id AND f.counter_b > d.counter_a')) v(n, q)
ORDER BY n;

-- a dimension whose tracked unique key is NULL in a row: ending that row (DELETE, UPDATE) is a change the next statement sees
CREATE TABLE dim_b (ref_id int UNIQUE, link_id int NOT NULL, counter_a int) WITH (autovacuum_enabled = false);
INSERT INTO dim_b SELECT CASE WHEN i IN (7, 8) THEN NULL ELSE i END, i, i * 10 FROM generate_series(0, 99) i;
CREATE TABLE facts_b (id int PRIMARY KEY, ref_id int, link_id int) WITH (autovacuum_enabled = false);
INSERT INTO facts_b SELECT i, i % 100, i % 100 FROM generate_series(1, 2000) i;
CREATE INDEX dim_b_col ON dim_b USING sift_col (ref_id, link_id, counter_a) WITH (track_changes = 'ref_id');
CREATE INDEX facts_b_col ON facts_b USING sift_col (id, ref_id, link_id) WITH (connect = 'ref_id -> dim_b(ref_id)');
VACUUM (FREEZE, ANALYZE) dim_b, facts_b;
SELECT 'kept' AS step, answer(q, true) = answer(q, false) AS same FROM (SELECT 'SELECT count(*), sum(d.counter_a) FROM facts_b f JOIN dim_b d ON f.link_id = d.link_id' AS q) x;
DELETE FROM dim_b WHERE link_id = 7;
SELECT 'deleted' AS step, answer(q, true) = answer(q, false) AS same FROM (SELECT 'SELECT count(*), sum(d.counter_a) FROM facts_b f JOIN dim_b d ON f.link_id = d.link_id' AS q) x;
UPDATE dim_b SET counter_a = 1 WHERE link_id = 8;
SELECT 'updated' AS step, answer(q, true) = answer(q, false) AS same FROM (SELECT 'SELECT count(*), sum(d.counter_a) FROM facts_b f JOIN dim_b d ON f.link_id = d.link_id' AS q) x;

-- a dimension read by an index-only scan, twice: its columns are the table's, and the second statement finds the table the first kept (enable_indexscan also prices the
-- index-only scans of PostgreSQL 17, which then reads the dimension by a Sift Join Filter)
RESET enable_indexscan;
CREATE INDEX dim_b_link ON dim_b (link_id);
VACUUM (ANALYZE) dim_b;
SELECT n, kept(q) AS cache, answer(q, true) = answer(q, false) AS same
FROM (VALUES (1), (2)) v(n), LATERAL (SELECT 'SELECT count(*) FROM facts_b f JOIN dim_b d ON f.ref_id = d.link_id WHERE f.ref_id IN (5, 9, 50)' AS q) x
ORDER BY n;
SELECT plan('SELECT count(*) FROM facts_b f JOIN dim_b d ON f.ref_id = d.link_id WHERE f.ref_id IN (5, 9, 50)') ~ 'Index Only Scan using dim_b_link' AS index_only;

RESET enable_seqscan;
RESET enable_bitmapscan;
DROP FUNCTION answer(text, bool), kept(text), plan(text);
DROP TABLE facts_b, dim_b, facts, dim_a;
