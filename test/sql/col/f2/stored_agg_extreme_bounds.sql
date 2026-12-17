-- The edges of the stored aggregates: sums far below zero, timestamps at the ends of their range and string dimensions read from the cubes of a sift_table, its
-- UPDATEs (the column deltas a cube repatches) and DELETEs (the dead rows a cube subtracts), and an AGG projection of a sift_col index. Every answer is compared
-- with a heap twin churned the same way; the second word says whether granules of the answer came from the cubes (preagg) or none did (scan).
SET client_min_messages = warning;
SET jit = off;
SET timezone = 'UTC';
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE FUNCTION answer(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO r;
	RETURN r;
END $$;

CREATE FUNCTION counter(q text, pat text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE l text;
		n int := 0;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off) ' || q LOOP
		n := n + coalesce(substring(l from pat)::int, 0);
	END LOOP;
	RETURN n;
END $$;

-- q names the table @T: its answer against the heap twin's (@T || 'h')
CREATE FUNCTION chk(tbl text, q text) RETURNS text LANGUAGE sql AS $$
	SELECT CASE WHEN answer(replace(q, '@T', tbl)) = answer(replace(q, '@T', tbl || 'h')) THEN 'same' ELSE 'DIFF' END || ' ' ||
		   CASE WHEN counter(replace(q, '@T', tbl), '(\d+) answered from stored aggregates') > 0 THEN 'preagg' ELSE 'scan' END $$;

CREATE PROCEDURE apply(tbl text, sql text) LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE replace(sql, '@T', tbl);
	EXECUTE replace(sql, '@T', tbl || 'h');
END $$;

CREATE FUNCTION checks(tbl text) RETURNS TABLE (label text, result text) LANGUAGE sql AS $$
	VALUES ('global', chk(tbl, 'SELECT count(*), sum(v), avg(v), min(v), max(v) FROM @T')),
		   ('int key', chk(tbl, 'SELECT g, count(*), sum(v) FROM @T GROUP BY g')),
		   ('string key', chk(tbl, 'SELECT s, count(*), sum(v) FROM @T GROUP BY s')),
		   ('two keys', chk(tbl, 'SELECT g, s, sum(v) FROM @T GROUP BY g, s')),
		   ('time edges', chk(tbl, 'SELECT g, min(ts), max(ts) FROM @T GROUP BY g')) $$;

CREATE TABLE b (id int PRIMARY KEY, g int, s text, v int8, ts timestamp) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('b', 'preagg', 'cube(g: v; s: v)') IS NOT NULL AS option_set;
CREATE TABLE bh (id int PRIMARY KEY, g int, s text, v int8, ts timestamp) WITH (autovacuum_enabled = false);
CALL apply('b', $q$INSERT INTO @T SELECT i, i % 5, 'label-' || (i % 7) || repeat('x', i % 3),
	CASE WHEN i % 13 = 0 THEN -1000000000000 * (i % 9 + 1) ELSE -(i::int8 * 7919) END,
	CASE i % 4 WHEN 0 THEN '4713-01-01 00:00:00 BC'::timestamp WHEN 1 THEN '294276-12-31 23:59:59'::timestamp ELSE '2000-01-01'::timestamp + i * interval '1 hour' END
	FROM generate_series(1, 20000) i$q$);
SELECT sift.table_maintain('b') IS NOT NULL AS maintained;
VACUUM (FREEZE) b, bh;
ANALYZE b;
SELECT 'fresh' AS churn, * FROM checks('b');

-- a negative measure moves further down: the cells repatch it from the column deltas
CALL apply('b', 'UPDATE @T SET v = v - 1000000000000 WHERE id % 997 = 3');
SELECT 'update' AS churn, * FROM checks('b');
-- dead rows of negative sums: the cells subtract them
CALL apply('b', 'DELETE FROM @T WHERE id % 701 = 5');
SELECT 'delete' AS churn, * FROM checks('b');
SELECT counter('SELECT s, count(*), sum(v) FROM b GROUP BY s', '(\d+) corrected for dead rows') > 0 AS delete_corrected;
VACUUM b, bh;
SELECT 'vacuumed' AS churn, * FROM checks('b');

-- a derived preaggregate index of the same rows, churned the same way
CREATE TABLE p (id int, g int, v int8, ts timestamp);
INSERT INTO p SELECT id, g, v, ts FROM bh;
CREATE TABLE ph (LIKE p);
INSERT INTO ph SELECT * FROM p;
CREATE INDEX p_col ON p USING sift_col (id, g, v, ts) WITH (key_order = 'id', preagg = 'off');
VACUUM (FREEZE, ANALYZE) p, ph;
CREATE INDEX p_by_g ON p USING sift_preagg (g) INCLUDE (v) WITH (measures = 'count(*), sum(v), min(v), max(v)', granularity = 'granule', base = 'p_col');
SELECT 'preagg fresh' AS churn, chk('p', 'SELECT g, count(*), sum(v), min(v), max(v) FROM @T GROUP BY g') AS result;
CALL apply('p', 'UPDATE @T SET v = v - 3000000000000 WHERE id % 499 = 1');
CALL apply('p', 'DELETE FROM @T WHERE id % 307 = 2');
SELECT 'preagg churned' AS churn, chk('p', 'SELECT g, count(*), sum(v), min(v), max(v) FROM @T GROUP BY g') AS result;
VACUUM p, ph;
SELECT sift.maintain('p_by_g') IS NOT NULL AS maintained_p;
SELECT 'preagg vacuumed' AS churn, chk('p', 'SELECT g, count(*), sum(v), min(v), max(v) FROM @T GROUP BY g') AS result;

DROP TABLE b, bh, p, ph;
DROP PROCEDURE apply(text, text);
DROP FUNCTION checks(text), chk(text, text), counter(text, text), answer(text);
