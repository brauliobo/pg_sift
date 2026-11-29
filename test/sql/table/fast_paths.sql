-- A sift_table answers the point lookups, the text matches and the ORDER BY .. LIMIT of a ClickBench-style table on the fast paths of the aggregate scan, and every answer is the heap's: a lookup of a sort
-- column from the cells of its projection, a <> of an integer column as a scan key, a text =, <> or LIKE of a literal over the bytes of the strings, a Top-N of rows and a text or computed key on the compute threads.
-- Every query is run on the table with the aggregate scan on, and on a heap twin holding the same rows; the sorted rows are compared; the first word says they agree, the second that the plan is the node's,
-- the third that the answer is not empty.
-- requires: build col
CREATE EXTENSION IF NOT EXISTS pg_sift CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 3;
SET jit = off;
SET work_mem = '256MB';
SET sift.agg_force = on;
\ir test/common/sql/agg/base.sql

CREATE FUNCTION node_is(q text, node text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l LIKE '%Custom Scan (' || node || ')%' THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;
CREATE FUNCTION check_fast(name text, node text, q text) RETURNS TABLE (label text, same bool, on_node bool, nonempty bool) LANGUAGE plpgsql AS $$
DECLARE a text := runq(q, true); b text := runq(replace(q, ' ft', ' fh'), false);
BEGIN
	RETURN QUERY SELECT name, a = b, node_is(q, node), b <> '[]' AND b NOT LIKE 'ERR%';
END $$;

CREATE TABLE ft (id int, uid bigint, ev timestamp, adv int, rw int, ph text, url text, ctr numeric(12,2)) USING sift_table;
INSERT INTO ft SELECT i, (i::bigint * 7919) % 3000, timestamp '2024-01-01' + i * interval '7 seconds', CASE WHEN i % 4 = 0 THEN 0 ELSE i % 30 END, i % 200,
	CASE WHEN i % 5 = 0 THEN '' WHEN i % 17 = 0 THEN NULL ELSE 'phrase ' || (i % 411) END,
	'http://' || CASE WHEN i % 9 = 0 THEN 'www.google.com' ELSE 'site' || (i % 23) || '.example.org' END || '/p' || (i % 977),
	(i % 1000) / 8.0
-- 300000 rows are 37 granules of 8192, spread over the parts that sift.parts counts below, for the fast paths to skip some and read others
FROM generate_series(1, 300000) i;
CREATE TABLE fh (LIKE ft);
INSERT INTO fh SELECT * FROM ft;
SELECT sift.create_projection('ft', 'p_by_uid', 'ORDER BY uid') AS projection;
VACUUM (FREEZE, ANALYZE) ft;
SELECT sum(granules) > 16 AS many_granules FROM sift.parts('ft'::regclass);

\echo == a point lookup of a sort column is answered from the cells of its projection
SELECT * FROM check_fast('lookup', 'Sift Projection Scan', $q$ SELECT uid FROM ft WHERE uid = 1234 $q$);
SELECT * FROM check_fast('lookup of a range', 'Sift Projection Scan', $q$ SELECT uid FROM ft WHERE uid BETWEEN 10 AND 12 $q$);
SELECT * FROM check_fast('lookup of the whole row', 'Sift Projection Scan', $q$ SELECT * FROM ft WHERE uid = 1234 $q$);
SELECT * FROM check_fast('lookup of a column the projection does not sort', 'Sift Projection Scan', $q$ SELECT uid, ph FROM ft WHERE uid = 1234 $q$);
DELETE FROM ft WHERE uid = 1234 AND id % 20000 < 10000;
DELETE FROM fh WHERE uid = 1234 AND id % 20000 < 10000;
SELECT * FROM check_fast('lookup after a delete', 'Sift Projection Scan', $q$ SELECT uid FROM ft WHERE uid = 1234 $q$);
INSERT INTO ft SELECT 400000 + i, 1234, timestamp '2025-01-01' + i * interval '1 second', 1, 1, 'new', 'http://new', 1 FROM generate_series(1, 5) i;
INSERT INTO fh SELECT * FROM ft WHERE id > 400000;
SELECT * FROM check_fast('lookup after an insert', 'Sift Projection Scan', $q$ SELECT uid FROM ft WHERE uid = 1234 $q$);
VACUUM (FREEZE, ANALYZE) ft;

\echo == a text =, <> or LIKE of a literal is decided on the bytes of the strings
SELECT * FROM check_fast('contains', 'Sift Aggregate', $q$ SELECT count(*), sum(rw) FROM ft WHERE url LIKE '%google%' $q$);
SELECT * FROM check_fast('contains, grouped', 'Sift Aggregate', $q$ SELECT adv, count(*) FROM ft WHERE url LIKE '%google%' GROUP BY 1 $q$);
SELECT * FROM check_fast('not contains', 'Sift Aggregate', $q$ SELECT count(*) FROM ft WHERE url NOT LIKE '%google%' $q$);
SELECT * FROM check_fast('prefix', 'Sift Aggregate', $q$ SELECT count(*) FROM ft WHERE url LIKE 'http://site1%' $q$);
SELECT * FROM check_fast('suffix', 'Sift Aggregate', $q$ SELECT count(*) FROM ft WHERE url LIKE '%/p1' $q$);
SELECT * FROM check_fast('equal', 'Sift Aggregate', $q$ SELECT count(*) FROM ft WHERE ph = 'phrase 7' $q$);
SELECT * FROM check_fast('not equal', 'Sift Aggregate', $q$ SELECT count(*), sum(adv) FROM ft WHERE ph <> '' $q$);
SELECT * FROM check_fast('two text quals', 'Sift Aggregate', $q$ SELECT ph, count(*) FROM ft WHERE ph <> '' AND url LIKE '%google%' GROUP BY 1 $q$);
SELECT * FROM check_fast('a pattern with _', 'Sift Aggregate', $q$ SELECT count(*) FROM ft WHERE url LIKE 'http://site_.example.org%' $q$);

\echo == a <> of an integer column is a scan key
SELECT * FROM check_fast('integer <>', 'Sift Aggregate', $q$ SELECT count(*), sum(rw) FROM ft WHERE adv <> 0 $q$);
SELECT * FROM check_fast('integer <>, grouped', 'Sift Aggregate', $q$ SELECT adv, count(*) FROM ft WHERE adv <> 0 GROUP BY 1 $q$);

\echo == a text key and a computed key on the compute threads
SELECT * FROM check_fast('text key', 'Sift Aggregate', $q$ SELECT ph, count(*), sum(rw) FROM ft GROUP BY 1 $q$);
SELECT * FROM check_fast('text key, filtered', 'Sift Aggregate', $q$ SELECT url, count(*) FROM ft WHERE ph <> '' GROUP BY 1 $q$);
SELECT * FROM check_fast('distinct text', 'Sift Aggregate', $q$ SELECT count(DISTINCT ph) FROM ft $q$);
SELECT * FROM check_fast('computed numeric key', 'Sift Aggregate', $q$ SELECT extract(minute FROM ev) AS m, count(*) FROM ft GROUP BY 1 $q$);
SELECT * FROM check_fast('two keys', 'Sift Aggregate', $q$ SELECT adv, ph, count(*) FROM ft WHERE ph <> '' GROUP BY 1, 2 $q$);

\echo == ORDER BY .. LIMIT of the rows
SELECT * FROM check_fast('top by time', 'Sift Ordered Scan', $q$ SELECT ph FROM ft WHERE ph <> '' ORDER BY ev LIMIT 10 $q$);
SELECT * FROM check_fast('top by time, descending', 'Sift Ordered Scan', $q$ SELECT ph FROM ft WHERE ph <> '' ORDER BY ev DESC LIMIT 10 $q$);
SELECT * FROM check_fast('top by text', 'Sift Ordered Scan', $q$ SELECT ph FROM ft WHERE ph <> '' ORDER BY ph LIMIT 10 $q$);
SELECT * FROM check_fast('top by time and text', 'Sift Ordered Scan', $q$ SELECT ph FROM ft WHERE ph <> '' ORDER BY ev, ph LIMIT 10 $q$);
SELECT * FROM check_fast('top of a match, whole rows', 'Sift Ordered Scan', $q$ SELECT * FROM ft WHERE url LIKE '%google%' ORDER BY ev LIMIT 10 $q$);

DROP FUNCTION check_fast(text, text, text), node_is(text, text), outcome(text, bool), runs_in_scan(text), pushed(text), runq(text, bool);
DROP TABLE ft, fh;
DROP EXTENSION pg_sift;
