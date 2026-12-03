-- ALTER INDEX .. SET of the analyzer on a BM25 index of a materialized view that holds no rows (made WITH NO DATA, or refreshed WITH NO DATA): the build wrote its metapage and an
-- empty directory, so the check of the documents analyzed with other options reads it and finds none.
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

DROP TABLE ai_docs CASCADE;
