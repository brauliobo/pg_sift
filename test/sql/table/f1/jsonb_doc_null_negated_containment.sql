-- Format 1 sift_table: IS [NOT] NULL of a jsonb document and NOT (doc @> ...) are answered from the stored segment (the NULLs of the
-- document's image and the leaves of its paths), not by reading each row again. Answers match stock PostgreSQL across SQL NULL documents,
-- JSON null values, missing keys, other JSON types, documents that are no object, rows still in the write buffer and a jsonb column added
-- after the segments were written; no row is read again from the table.
SET client_min_messages = warning;
SET sift.test_create_format1 = on;
SET max_parallel_workers_per_gather = 0;

\ir test/common/sql/agg/base.sql

CREATE FUNCTION rows_reread(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j;
	RETURN coalesce((SELECT sum((p #>> '{}')::bigint) FROM jsonb_path_query(j, 'lax $.**."Rows Reread From Heap"') p), 0);
END $$;

CREATE FUNCTION check_doc(name text, q text) RETURNS TABLE (label text, scan bool, same bool, reread bigint) LANGUAGE plpgsql AS $$
BEGIN
	RETURN QUERY SELECT name, runs_in_scan(q), outcome(q, false) = outcome(q, true), rows_reread(q);
END $$;

CREATE TABLE jn (id int, g text, doc jsonb) USING sift_table;
SELECT sift.table_set_paths('jn', 'doc', 'doc.flag text, doc.n float8') IS NOT NULL AS paths;
INSERT INTO jn SELECT i, 'g' || i % 3, CASE i % 9
	WHEN 0 THEN NULL
	WHEN 1 THEN '{"flag": "ok", "n": 1}'
	WHEN 2 THEN '{"flag": "no", "n": 2}'
	WHEN 3 THEN '{"flag": null}'
	WHEN 4 THEN '{"n": 3}'
	WHEN 5 THEN '{"flag": 1}'
	WHEN 6 THEN '["ok"]'
	WHEN 7 THEN '"ok"'
	ELSE '{"flag": "ok", "other": {"flag": "no"}}' END::jsonb
FROM generate_series(1, 3000) i;
VACUUM ANALYZE jn;
INSERT INTO jn VALUES (3001, 'g0', NULL), (3002, 'g1', '{"flag": "no"}'), (3003, 'g2', '{"flag": "ok"}');

SELECT * FROM check_doc('doc is null', 'SELECT count(*) FROM jn WHERE doc IS NULL');
SELECT * FROM check_doc('doc is not null by group', 'SELECT g, count(*) FROM jn WHERE doc IS NOT NULL GROUP BY 1');
SELECT * FROM check_doc('not contains', $q$SELECT g, count(*) FROM jn WHERE NOT (doc @> '{"flag": "ok"}') GROUP BY 1$q$);
SELECT * FROM check_doc('contains is false', $q$SELECT count(*) FROM jn WHERE (doc @> '{"flag": "ok"}') IS FALSE$q$);
SELECT * FROM check_doc('contains is not true', $q$SELECT count(*) FROM jn WHERE (doc @> '{"flag": "ok"}') IS NOT TRUE$q$);
SELECT * FROM check_doc('contains', $q$SELECT g, count(*), sum(id) FROM jn WHERE doc @> '{"flag": "ok"}' GROUP BY 1$q$);
SELECT * FROM check_doc('contains two keys', $q$SELECT count(*) FROM jn WHERE doc @> '{"flag": "no", "n": 2}'$q$);
SELECT * FROM check_doc('null filter', 'SELECT count(*) FILTER (WHERE doc IS NULL), count(*) FILTER (WHERE doc IS NOT NULL) FROM jn');
SELECT * FROM check_doc('null or key', $q$SELECT count(*) FROM jn WHERE doc IS NULL OR doc ->> 'flag' = 'no'$q$);

SELECT count(*) FILTER (WHERE doc IS NULL) AS nulls, count(*) FILTER (WHERE NOT (doc @> '{"flag": "ok"}')) AS not_ok FROM jn;

-- a jsonb column the segments were written without: SQL NULL, then the default of ADD COLUMN
ALTER TABLE jn ADD COLUMN late jsonb;
SELECT * FROM check_doc('added column is null', 'SELECT count(*) FROM jn WHERE late IS NULL');
ALTER TABLE jn ADD COLUMN late_d jsonb DEFAULT '{"flag": "ok"}';
SELECT * FROM check_doc('added default is not null', 'SELECT count(*) FROM jn WHERE late_d IS NOT NULL');

DROP FUNCTION check_doc(text, text), outcome(text, bool), runs_in_scan(text), pushed, runq;
DROP FUNCTION rows_reread(text);
DROP TABLE jn;
