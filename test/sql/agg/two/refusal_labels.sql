-- Two-level aggregate refusal labels and taxonomy:
-- EXPLAIN (SIFT) uses the registered human-readable candidate label
-- ("Two-Level Aggregate", not raw "two_level") and preserves the exact
-- AggRefusal slug ([key], [aggregate]) instead of collapsing outer-key
-- refusals into [aggregate].

SELECT current_setting('server_version_num')::int >= 180000 AS is_pg18 \gset
\if :is_pg18

\set ON_ERROR_STOP on
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

DROP SCHEMA IF EXISTS two_refusal_labels CASCADE;
CREATE SCHEMA two_refusal_labels;
SET search_path = two_refusal_labels, public;

CREATE TABLE facts (
    id int PRIMARY KEY,
    ent_id int NOT NULL,
    dt date NOT NULL,
    val int NOT NULL,
    doc jsonb NOT NULL
);
INSERT INTO facts
SELECT g,
       (g % 20) + 1,
       DATE '2025-01-01' + (g % 90),
       (g % 100) + 1,
       jsonb_build_object('m', jsonb_build_object('a' || ((g % 10) + 1), (g % 100)::int))
FROM generate_series(1, 2000) g;

CREATE INDEX idx_col ON facts USING sift_col (id, ent_id, dt, val, doc)
    WITH (paths = 'doc.m.* int4');
CREATE INDEX pa_map ON facts USING sift_preagg (ent_id, date_trunc('month', dt::timestamp))
    WITH (base = 'idx_col', unnest = 'doc.m.*', measures = 'sum(value), count(value)', granularity = 'granule');
SELECT * FROM sift.maintain('two_refusal_labels.pa_map') \g /dev/null
ANALYZE facts;

CREATE FUNCTION show_refusals(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE
    line text;
BEGIN
    FOR line IN EXECUTE 'EXPLAIN (SIFT) ' || q LOOP
        IF line LIKE '%Sift Refusal:%' THEN
            RETURN NEXT regexp_replace(btrim(line), ' \(.*$', '');
        END IF;
    END LOOP;
END $$;

-- 1. Single-arm volatile GROUP BY key -> Aggregate [key]
SELECT show_refusals(
    'SELECT (ent_id::text || random()::text), sum(val) FROM two_refusal_labels.facts GROUP BY 1'
);

-- 2. Two-level unsupported outer aggregate -> Two-Level Aggregate [aggregate]
SELECT show_refusals(
    $q$
    SELECT arm, key, array_agg(s ORDER BY s)
    FROM (
        SELECT 'arm1' AS arm, e.key, sum((e.value)::int) AS s
        FROM two_refusal_labels.facts f, LATERAL jsonb_each_text(f.doc->'m') e
        WHERE f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-02-01'
        GROUP BY f.id, e.key
        UNION ALL
        SELECT 'arm2' AS arm, e.key, sum((e.value)::int) AS s
        FROM two_refusal_labels.facts f, LATERAL jsonb_each_text(f.doc->'m') e
        WHERE f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-03-01'
        GROUP BY f.id, e.key
    ) u
    GROUP BY arm, key
    $q$
);

-- 3. Two-level volatile outer GROUP BY key -> Two-Level Aggregate [key]
SELECT show_refusals(
    $q$
    SELECT (key || random()::text), sum(s)
    FROM (
        SELECT 'arm1' AS arm, e.key, sum((e.value)::int) AS s
        FROM two_refusal_labels.facts f, LATERAL jsonb_each_text(f.doc->'m') e
        WHERE f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-02-01'
        GROUP BY f.id, e.key
        UNION ALL
        SELECT 'arm2' AS arm, e.key, sum((e.value)::int) AS s
        FROM two_refusal_labels.facts f, LATERAL jsonb_each_text(f.doc->'m') e
        WHERE f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-03-01'
        GROUP BY f.id, e.key
    ) u
    GROUP BY 1
    $q$
);

DROP SCHEMA two_refusal_labels CASCADE;

\else
SELECT 'skip: EXPLAIN (SIFT) requires PostgreSQL 18+';
\endif
