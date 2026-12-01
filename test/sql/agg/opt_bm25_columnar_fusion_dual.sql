SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE TABLE docs (id int, parent_id int, category_id int, body text, deleted_at date);
CREATE TABLE docs_col (LIKE docs);
CREATE TABLE docs_table (LIKE docs) USING sift_table;

INSERT INTO docs
SELECT i, i % 100, i % 7,
       CASE WHEN i % 11 = 0 THEN NULL
            WHEN i % 13 = 0 THEN 'gamma rare'
            WHEN i % 3 = 0 THEN 'alpha beta alpha'
            WHEN i % 3 = 1 THEN 'beta alpha'
            ELSE 'alpha gamma beta' END,
       CASE WHEN i % 17 = 0 THEN DATE '2026-01-01' END
FROM generate_series(1, 1200) i;
INSERT INTO docs_col SELECT * FROM docs;
INSERT INTO docs_table SELECT * FROM docs;
CREATE INDEX ON docs USING sift (body);
CREATE INDEX ON docs_col USING sift (body);
CREATE INDEX ON docs_table USING sift (body);
CREATE INDEX ON docs_col USING sift_col (parent_id, deleted_at, category_id, id);
SELECT busy FROM sift.table_maintain('docs_table') \gset
VACUUM (FREEZE, ANALYZE) docs;
VACUUM (FREEZE, ANALYZE) docs_col;
VACUUM (FREEZE, ANALYZE) docs_table;

CREATE FUNCTION pg_temp.check_fusion(compare_heap_scores boolean) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    rel text;
    query text;
    shape text;
    stmt text;
    plan json;
    got jsonb;
    want jsonb;
BEGIN
    FOREACH rel IN ARRAY ARRAY['docs_col', 'docs_table'] LOOP
        FOREACH query IN ARRAY ARRAY['alpha', '"alpha beta" OR gamma', 'alpha AND NOT "gamma alpha"', 'NOT rare'] LOOP
            FOREACH shape IN ARRAY ARRAY[
                'SELECT count(*) FROM %I WHERE parent_id = 7 AND deleted_at IS NULL AND body @@> %L',
                'SELECT id FROM %I WHERE parent_id = 7 AND deleted_at IS NULL AND body @@> %L ORDER BY 1',
                'SELECT category_id, count(*) FROM %I WHERE parent_id = 7 AND deleted_at IS NULL AND body @@> %L GROUP BY 1 ORDER BY 1',
                'SELECT id, sift.score(ctid) AS score FROM %I WHERE parent_id = 7 AND deleted_at IS NULL AND body @@> %L ORDER BY score DESC, id LIMIT 5'
            ] LOOP
                stmt := format(shape, rel, query);
                IF query IN ('alpha', '"alpha beta" OR gamma', 'NOT rare') THEN
                    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, COSTS OFF, FORMAT JSON) ' || stmt INTO plan;
                    IF NOT jsonb_path_exists(plan::jsonb, '$.**."Search Strategy" ? (@ == "Columnar filter first")') THEN
                        RAISE EXCEPTION '% chose %', stmt, plan;
                    END IF;
                END IF;
                EXECUTE 'SELECT jsonb_agg(q) FROM (' || stmt || ') q' INTO got;
                EXECUTE 'SELECT jsonb_agg(q) FROM (' ||
                    replace(format(shape, CASE WHEN shape LIKE '%sift.score%' THEN rel ELSE 'docs' END, query),
                            'WHERE ', 'WHERE random() < 2 AND ') || ') q' INTO want;
                IF got IS DISTINCT FROM want THEN
                    RAISE EXCEPTION '% returned %, expected %', stmt, got, want;
                END IF;
                IF compare_heap_scores AND shape LIKE '%sift.score%' THEN
                    EXECUTE 'SELECT jsonb_agg(q) FROM (' || format(shape, 'docs', query) || ') q' INTO want;
                    IF got IS DISTINCT FROM want THEN
                        RAISE EXCEPTION '% returned %, expected heap scores %', stmt, got, want;
                    END IF;
                END IF;
            END LOOP;
        END LOOP;

        stmt := format('SELECT count(*) FROM %I WHERE parent_id >= 0 AND body @@> %L', rel, 'rare');
        EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, COSTS OFF, FORMAT JSON) ' || stmt INTO plan;
        IF NOT jsonb_path_exists(plan::jsonb, '$.**."Search Strategy" ? (@ == "BM25 search first")')
           AND NOT jsonb_path_exists(plan::jsonb, '$.**."Custom Plan Provider" ? (@ == "Sift BM25 Search")')
           AND NOT jsonb_path_exists(plan::jsonb, '$.**."Index Name" ? (@ == $index)',
                                     jsonb_build_object('index', rel || '_body_idx')) THEN
            RAISE EXCEPTION '% chose %', stmt, plan;
        END IF;
    END LOOP;
    RETURN true;
END $$;

SELECT pg_temp.check_fusion(true) AS passed;

BEGIN;
UPDATE docs SET parent_id = 7, body = 'alpha beta' WHERE id = 8;
UPDATE docs_col SET parent_id = 7, body = 'alpha beta' WHERE id = 8;
UPDATE docs_table SET parent_id = 7, body = 'alpha beta' WHERE id = 8;
DELETE FROM docs WHERE id = 107;
DELETE FROM docs_col WHERE id = 107;
DELETE FROM docs_table WHERE id = 107;
INSERT INTO docs VALUES (1201, 7, 1, 'alpha alpha beta', NULL);
INSERT INTO docs_col SELECT * FROM docs WHERE id = 1201;
INSERT INTO docs_table SELECT * FROM docs WHERE id = 1201;
SELECT pg_temp.check_fusion(false) AS passed;
ROLLBACK;

DROP TABLE docs, docs_col, docs_table;
DROP EXTENSION pg_sift;
