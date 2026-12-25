-- Short-circuiting BoolExpr (AND/OR) with jsonb_array_length(doc) in FILTER (WHERE ...):
-- Format 2 chooses Sift Aggregate and preserves PostgreSQL error-ordering semantics.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET sift.test_create_format1 = off;

CREATE TABLE dims (
    id int PRIMARY KEY,
    c1 text,
    active boolean NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO dims VALUES
    (1, 'none', true),
    (2, 'all',  true),
    (3, 'part', true),
    (4, 'wc',   true),
    (5, NULL,   true),
    (6, 'wc',   false);
ANALYZE dims;

CREATE TABLE facts (
    id int NOT NULL,
    dim_id int NOT NULL,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

-- Valid JSONB arrays across all active dimension rows.
INSERT INTO facts
SELECT g,
       1 + ((g - 1) % 4),
       CASE g % 3
           WHEN 0 THEN '[]'::jsonb
           WHEN 1 THEN '[{"k1":"a"}]'::jsonb
           ELSE '[{"k1":"a"},{"k1":"b"}]'::jsonb
       END
FROM generate_series(1, 240) g;

-- Non-array JSONB rows testing short-circuit vs raising paths.
INSERT INTO facts VALUES
    (1001, 1, '{"k1":"obj"}'),
    (1002, 2, '{"k1":"obj"}'),
    (1003, 3, '42'),
    (1004, 4, '{"k1":"obj"}'),
    (1005, 5, '{"k1":"obj"}'),
    (1006, 6, '{"k1":"obj"}');

CREATE INDEX facts_col ON facts
    USING sift_col (id, dim_id, doc)
    WITH (key_order = 'id', paths = 'doc[]{k1 text}', preagg = 'off');

VACUUM ANALYZE facts;
SELECT sift._test_index_format('facts_col') AS f2;

CREATE FUNCTION probe_bool_len(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    plan_txt text;
    has_sift bool;
    res_on text;
    res_off text;
BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) ' || q INTO plan_txt;
    has_sift := plan_txt LIKE '%Sift Aggregate%';
    BEGIN
        EXECUTE 'SELECT r::text FROM (' || q || ') r' INTO res_on;
    EXCEPTION WHEN OTHERS THEN
        res_on := 'ERR[' || SQLSTATE || '] ' || SQLERRM;
    END;

    SET LOCAL sift.enable_agg = off;
    BEGIN
        EXECUTE 'SELECT r::text FROM (' || q || ') r' INTO res_off;
    EXCEPTION WHEN OTHERS THEN
        res_off := 'ERR[' || SQLSTATE || '] ' || SQLERRM;
    END;
    SET LOCAL sift.enable_agg = on;

    RETURN CASE WHEN has_sift THEN 'sift ' ELSE 'plain ' END
        || CASE WHEN res_on IS NOT DISTINCT FROM res_off THEN 'match ' ELSE 'DIFF(off=' || coalesce(res_off, '<null>') || ') ' END
        || coalesce(res_on, '<null>');
END $$;

-- 1. Valid JSONB arrays only: Sift Aggregate chosen, exact parity.
SELECT 'valid_arrays' AS label, probe_bool_len($q$
    SELECT count(f.id) AS total_cnt,
           count(f.id) FILTER (WHERE ((d.c1 != 'none') AND ((d.c1 = 'all') OR (d.c1 != 'wc') OR (jsonb_array_length(f.doc) != 0))) IS TRUE) AS cond_cnt
    FROM facts f
    INNER JOIN dims d ON d.id = f.dim_id AND d.active IS TRUE
    WHERE f.id <= 240
$q$) AS outcome;

-- 2. Non-array JSONB on short-circuited rows (d.c1 = 'none', 'all', 'part') and join-dropped row (d.active = false): must NOT error.
SELECT 'short_circuit_ok' AS label, probe_bool_len($q$
    SELECT count(f.id) AS total_cnt,
           count(f.id) FILTER (WHERE ((d.c1 != 'none') AND ((d.c1 = 'all') OR (d.c1 != 'wc') OR (jsonb_array_length(f.doc) != 0))) IS TRUE) AS cond_cnt
    FROM facts f
    INNER JOIN dims d ON d.id = f.dim_id AND d.active IS TRUE
    WHERE f.id IN (1, 2, 3, 4, 1001, 1002, 1003, 1006)
$q$) AS outcome;

-- 3. Non-array JSONB on row where d.c1 = 'wc' (OR reaches jsonb_array_length): must raise same PG error as seqscan.
SELECT 'reaches_raise_wc' AS label, probe_bool_len($q$
    SELECT count(f.id) AS total_cnt,
           count(f.id) FILTER (WHERE ((d.c1 != 'none') AND ((d.c1 = 'all') OR (d.c1 != 'wc') OR (jsonb_array_length(f.doc) != 0))) IS TRUE) AS cond_cnt
    FROM facts f
    INNER JOIN dims d ON d.id = f.dim_id AND d.active IS TRUE
    WHERE f.id IN (1, 2, 1001, 1002, 1004)
$q$) AS outcome;

-- 4. Non-array JSONB on row where d.c1 IS NULL (NULL AND ... does not short-circuit in PG): must raise same PG error as seqscan.
SELECT 'reaches_raise_null' AS label, probe_bool_len($q$
    SELECT count(f.id) AS total_cnt,
           count(f.id) FILTER (WHERE ((d.c1 != 'none') AND ((d.c1 = 'all') OR (d.c1 != 'wc') OR (jsonb_array_length(f.doc) != 0))) IS TRUE) AS cond_cnt
    FROM facts f
    INNER JOIN dims d ON d.id = f.dim_id AND d.active IS TRUE
    WHERE f.id IN (1, 2, 1001, 1002, 1005)
$q$) AS outcome;

-- 5. Single-table native SiftClause OR: short-circuited non-array row must NOT error.
SELECT 'single_or_ok' AS label, probe_bool_len($q$
    SELECT count(f.id) AS total_cnt,
           count(f.id) FILTER (WHERE (f.dim_id = 2 OR jsonb_array_length(f.doc) != 0)) AS cond_cnt
    FROM facts f
    WHERE f.id IN (1, 2, 3, 1002)
$q$) AS outcome;

-- 6. Single-table native SiftClause OR: non-short-circuited non-array row must raise same PG error as seqscan.
SELECT 'single_or_raise' AS label, probe_bool_len($q$
    SELECT count(f.id) AS total_cnt,
           count(f.id) FILTER (WHERE (f.dim_id = 2 OR jsonb_array_length(f.doc) != 0)) AS cond_cnt
    FROM facts f
    WHERE f.id IN (1, 2, 1002, 1004)
$q$) AS outcome;

DROP FUNCTION probe_bool_len(text);
DROP TABLE facts, dims;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
