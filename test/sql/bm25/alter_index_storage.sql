-- ALTER INDEX .. SET of the analyzer on a BM25 index of a materialized view that holds no rows (made WITH NO DATA, or refreshed WITH NO DATA): the build wrote its metapage and an
-- empty directory, so the check of the documents analyzed with other options reads it and finds none. An index without blocks (a CREATE INDEX CONCURRENTLY that failed before its build
-- wrote one) has no directory to read: the check finds no document. A partitioned index has no storage, and PostgreSQL refuses SET on it before the check.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
\set VERBOSITY terse

CREATE TABLE ai_docs (id int, body text);
INSERT INTO ai_docs SELECT i, 'alpha beta ' || i FROM generate_series(1, 200) i;
CREATE MATERIALIZED VIEW ai_view AS SELECT id, body FROM ai_docs WITH NO DATA;
CREATE INDEX ai_view_bm ON ai_view USING sift (body);
SELECT pg_relation_size('ai_view_bm') > 0 AS has_blocks;
ALTER INDEX ai_view_bm SET (analyzer = keyword);
ALTER INDEX ai_view_bm RESET (analyzer);
REFRESH MATERIALIZED VIEW ai_view;
REFRESH MATERIALIZED VIEW ai_view WITH NO DATA;
SELECT pg_relation_size('ai_view_bm') > 0 AS has_blocks;
ALTER INDEX ai_view_bm SET (analyzer = keyword);

CREATE FUNCTION ai_body(id int, body text) RETURNS text IMMUTABLE LANGUAGE plpgsql AS $$ BEGIN IF id = 150 THEN RAISE EXCEPTION 'ai_body fails at %', id; END IF; RETURN body; END $$;
CREATE INDEX CONCURRENTLY ai_docs_bm ON ai_docs USING sift (ai_body(id, body));
SELECT indisvalid, pg_relation_size(indexrelid) > 0 AS has_blocks FROM pg_index WHERE indexrelid = 'ai_docs_bm'::regclass;
ALTER INDEX ai_docs_bm SET (analyzer = keyword);
SELECT reloptions FROM pg_class WHERE oid = 'ai_docs_bm'::regclass;
DROP INDEX ai_docs_bm;

CREATE TABLE ai_parts (id int, body text) PARTITION BY RANGE (id);
CREATE TABLE ai_parts_1 PARTITION OF ai_parts FOR VALUES FROM (0) TO (1000);
INSERT INTO ai_parts SELECT i, 'alpha beta ' || i FROM generate_series(1, 200) i;
CREATE INDEX ai_parts_bm ON ai_parts USING sift (body);
SELECT relkind, pg_relation_size(oid) > 0 AS has_blocks FROM pg_class WHERE oid = 'ai_parts_bm'::regclass;
ALTER INDEX ai_parts_bm SET (analyzer = keyword);
DROP INDEX ai_parts_bm;
SELECT count(*) AS partition_indexes FROM pg_index WHERE indrelid = 'ai_parts_1'::regclass;

DROP TABLE ai_docs CASCADE;
DROP TABLE ai_parts;
DROP FUNCTION ai_body(int, text);
