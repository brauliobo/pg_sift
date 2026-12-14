\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SET sift.backend_cache_kb = 0;
CREATE TABLE pairs (member_id int, group_id int, PRIMARY KEY (member_id, group_id));
INSERT INTO pairs VALUES (3,1), (1,1), (2,1), (2,2), (3,2);
INSERT INTO pairs SELECT i * 32771, 3 FROM generate_series(1, 49152) i;
CREATE INDEX pairs_col ON pairs USING sift_col (member_id, group_id) WITH (track_changes = 'ctid');
CREATE TABLE facts (id int, member_id int, day date, category text, metric int);
INSERT INTO facts
SELECT i, 1 + i % 3, date '2025-01-01' + 31 * (i % 3),
       CASE WHEN i = 1 THEN 'last' WHEN i % 5 <> 0 THEN (i % 4)::text END, i % 8
FROM generate_series(1, 49152) i;
INSERT INTO facts SELECT -i, i * 32771, date '2025-01-01', CASE WHEN i = 1 THEN 'added' ELSE (i % 4)::text END, i % 8 FROM generate_series(1, 49152) i;
VACUUM (ANALYZE) facts, pairs;
CREATE INDEX facts_col ON facts USING sift_col (id, member_id, day, category, metric)
WITH (key_order = 'member_id, day', track_changes = 'ctid');
CREATE INDEX facts_scope ON facts USING sift_scope (member_id, day)
WITH (pairs = 'pairs(member_id, group_id) using pairs_pkey', dims = 'category', measures = 'metric');
CREATE FUNCTION pg_temp.checked_bytes(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE p jsonb; n bigint;
BEGIN
    PERFORM sift._test_f2_scope_pack_stats(true);
    p := pg_temp.derived_plan(q);
    SELECT decompressed_bytes INTO n FROM sift._test_f2_scope_pack_stats(true);
    IF NOT pg_temp.derived_same(q) THEN RAISE EXCEPTION 'incorrect aggregate'; END IF;
    IF jsonb_path_exists(p, '$.**."Scope Source" ? (@ == "Stored summary")') THEN RETURN n; END IF;
    RETURN NULL;
END $$;
SELECT 'SELECT count(*), avg(metric), count(DISTINCT category) FROM facts
 JOIN pairs USING (member_id) WHERE group_id IN (1,2)
 AND day >= date ''2025-01-01'' AND day < date ''2025-04-01''' AS q,
 'SELECT count(*), sum(metric), avg(metric) FROM facts WHERE member_id IN (SELECT member_id FROM pairs WHERE group_id = %s)' AS plain,
 'SELECT count(DISTINCT member_id) FROM facts WHERE member_id IN (SELECT member_id FROM pairs WHERE group_id = 3)' AS members \gset
SELECT pg_temp.checked_bytes(format(:'plain', 1)) AS small, pg_temp.checked_bytes(format(:'plain', 3)) AS large,
       pg_temp.checked_bytes(:'members') AS extra \gset
SELECT :small > 0 AND :large BETWEEN 1 AND :small + 16384, :extra > :large;
SELECT pg_temp.checked_bytes(:'q') IS NOT NULL;
DELETE FROM facts WHERE id = 1;
SELECT pg_temp.checked_bytes(:'q') IS NOT NULL;
INSERT INTO facts VALUES (0, 2, date '2025-03-01', 'added', 4);
SELECT pg_temp.checked_bytes(:'q') IS NOT NULL;
INSERT INTO facts VALUES (0, 2, date '2025-02-01', 'new-a', 3), (0, 3, date '2025-03-01', 'new-b', 5);
SELECT pg_temp.derived_same(:'q');
DROP TABLE facts;
CREATE TABLE facts (member_id int, day date, category bigint);
INSERT INTO facts SELECT 1, date '2025-01-01', CASE WHEN i % 2 = 0 THEN '-9223372036854775808'::bigint END
FROM generate_series(1, 1024) i;
VACUUM (ANALYZE) facts;
CREATE INDEX facts_col ON facts USING sift_col (member_id, day, category)
WITH (key_order = 'member_id, day', track_changes = 'ctid');
CREATE INDEX facts_scope ON facts USING sift_scope (member_id, day)
WITH (pairs = 'pairs(member_id, group_id) using pairs_pkey', dims = 'category');
SELECT pg_temp.derived_same('SELECT count(DISTINCT category) FROM facts JOIN pairs USING (member_id) WHERE group_id = 1');
DROP TABLE facts, pairs;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
