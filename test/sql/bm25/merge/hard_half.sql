\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
SET statement_timeout = '2s';
SET max_parallel_maintenance_workers = 0;
CREATE EXTENSION pg_sift;
CREATE TABLE docs (id int, body text);
INSERT INTO docs SELECT i, 'alpha ' || md5(i::text) FROM generate_series(1, 4000) i;
CREATE INDEX docs_search ON docs USING sift (body) WITH (build_segments = 2, merge_fanin = 2, dead_rewrite_pct = 100);
SELECT set_config('sift.test_merge_max_kb', ceil(max(bytes) / 1024.0)::int::text, false) IS NOT NULL AS capped
FROM sift.segments('docs_search');
SELECT count(*) = 2 AND bool_and(bytes > current_setting('sift.test_merge_max_kb')::bigint * 512) AS oversized
FROM sift.segments('docs_search');
DELETE FROM docs WHERE id <= 1500;
VACUUM docs;
ALTER INDEX docs_search SET (dead_rewrite_pct = 25);
SELECT sift.merge('docs_search') = 1 AS merged;
SELECT count(*) = 2 AND coalesce(sum(dead_docs), 0) = 0 AS rewritten FROM sift.segments('docs_search');
SELECT count(*) = (SELECT count(*) FROM docs WHERE to_tsvector('simple', body) @@ 'alpha'::tsquery) AS matching
FROM docs WHERE body @@> 'alpha';
DROP TABLE docs;
DROP EXTENSION pg_sift;
