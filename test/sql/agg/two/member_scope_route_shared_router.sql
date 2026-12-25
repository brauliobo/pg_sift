-- Regression test: member-based Scope Route shares its built SiftScopeRouter
-- across all arms of a multi-arm Sift Two-Level Aggregate query via the
-- EState-scoped SharedRoute cache (probing sift_scope once instead of per arm).

SET sift.test_create_format1 = off;
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET synchronize_seqscans = off;
SET work_mem = '256MB';

DROP TABLE IF EXISTS mem1, facts CASCADE;

CREATE TABLE mem1 (
    scope_id int NOT NULL,
    ent_id   int NOT NULL,
    PRIMARY KEY (scope_id, ent_id)
);

-- 40 scopes x 2 entities = 80 entities, plus overlapping scope 100.
INSERT INTO mem1
SELECT (e - 1) / 2 + 1, e
FROM generate_series(1, 80) e;
INSERT INTO mem1 VALUES (100, 1), (100, 2), (100, 3), (100, 4);

CREATE TABLE facts (
    id     bigserial PRIMARY KEY,
    ent_id int NOT NULL,
    dt     date NOT NULL,
    c1     int NOT NULL,
    v1     int NOT NULL,
    doc    jsonb NOT NULL
);

INSERT INTO facts (ent_id, dt, c1, v1, doc)
SELECT
    ((g - 1) / 1000) + 1,
    DATE '2025-01-01' + ((g - 1) % 20),
    ((g - 1) % 4) + 1,
    (g % 10) + 1,
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('k1', ((g - 1) % 20) + 1, 'tag', 'a', 'val', (g % 5) + 1),
            jsonb_build_object('k1', ((g + 3) % 20) + 1, 'tag', 'b', 'val', (g % 7) + 1)
        )
    )
FROM generate_series(1, 80000) g; -- multi-granule fact table for shared scope-router cost and plan

SET client_min_messages = warning;
CREATE INDEX facts_col_idx ON facts USING sift_col (id, ent_id, dt, c1, v1, doc)
  WITH (paths = 'doc.items[]{k1 int4, tag text, val int4}');
SELECT count(*) >= 0 AS maintained FROM sift.maintain('facts_col_idx');

CREATE INDEX facts_scope_a ON facts USING sift_scope (ent_id, dt)
  WITH (base = 'facts_col_idx', pairs = 'mem1(ent_id, scope_id)', dims = 'c1', measures = 'v1');

CREATE INDEX facts_list_preagg ON facts USING sift_preagg (ent_id)
  WITH (base = 'facts_col_idx', unnest = 'doc.items[]', dims = 'k1, tag', measures = 'count(*), sum(val), count(distinct id)', granularity = 'part');
SELECT count(*) >= 0 AS maintained FROM sift.maintain('facts_list_preagg');

VACUUM ANALYZE facts;
ANALYZE mem1;
RESET client_min_messages;

CREATE TEMP TABLE res_on AS
WITH scoped AS MATERIALIZED (
    SELECT ent_id FROM mem1 WHERE scope_id = 1
    INTERSECT
    SELECT ent_id FROM mem1 WHERE scope_id = 100
)
SELECT k1, sum(cnt) AS total_cnt, sum(sval) AS total_val
FROM (
    SELECT (it->>'k1')::int AS k1, count(*) AS cnt, sum((it->>'val')::int) AS sval
    FROM facts f JOIN scoped s ON s.ent_id = f.ent_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    WHERE it->>'tag' = 'a'
    GROUP BY 1
    UNION ALL
    SELECT (it->>'k1')::int AS k1, count(*) AS cnt, sum((it->>'val')::int) AS sval
    FROM facts f JOIN scoped s ON s.ent_id = f.ent_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    WHERE it->>'tag' = 'b'
    GROUP BY 1
    UNION ALL
    SELECT (it->>'k1')::int AS k1, count(*) AS cnt, sum((it->>'val')::int) AS sval
    FROM facts f JOIN scoped s ON s.ent_id = f.ent_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    WHERE it->>'tag' = 'a' AND f.c1 >= 1
    GROUP BY 1
) u
GROUP BY k1;

SET sift.enable_agg = off;
CREATE TEMP TABLE res_off AS
WITH scoped AS MATERIALIZED (
    SELECT ent_id FROM mem1 WHERE scope_id = 1
    INTERSECT
    SELECT ent_id FROM mem1 WHERE scope_id = 100
)
SELECT k1, sum(cnt) AS total_cnt, sum(sval) AS total_val
FROM (
    SELECT (it->>'k1')::int AS k1, count(*) AS cnt, sum((it->>'val')::int) AS sval
    FROM facts f JOIN scoped s ON s.ent_id = f.ent_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    WHERE it->>'tag' = 'a'
    GROUP BY 1
    UNION ALL
    SELECT (it->>'k1')::int AS k1, count(*) AS cnt, sum((it->>'val')::int) AS sval
    FROM facts f JOIN scoped s ON s.ent_id = f.ent_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    WHERE it->>'tag' = 'b'
    GROUP BY 1
    UNION ALL
    SELECT (it->>'k1')::int AS k1, count(*) AS cnt, sum((it->>'val')::int) AS sval
    FROM facts f JOIN scoped s ON s.ent_id = f.ent_id
    CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
    WHERE it->>'tag' = 'a' AND f.c1 >= 1
    GROUP BY 1
) u
GROUP BY k1;
RESET sift.enable_agg;

CREATE TEMP TABLE scope_scans (
    phase text PRIMARY KEY,
    scans bigint NOT NULL
);

SELECT pg_stat_force_next_flush();
INSERT INTO scope_scans
SELECT 'before', COALESCE(idx_scan, 0)
FROM pg_stat_user_indexes
WHERE indexrelname = 'facts_scope_a';

WITH scoped AS MATERIALIZED (
    SELECT ent_id FROM mem1 WHERE scope_id = 1
    INTERSECT
    SELECT ent_id FROM mem1 WHERE scope_id = 100
)
SELECT count(*) > 0 AS non_empty
FROM (
    SELECT k1, sum(cnt) AS total_cnt, sum(sval) AS total_val
    FROM (
        SELECT (it->>'k1')::int AS k1, count(*) AS cnt, sum((it->>'val')::int) AS sval
        FROM facts f JOIN scoped s ON s.ent_id = f.ent_id
        CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
        WHERE it->>'tag' = 'a'
        GROUP BY 1
        UNION ALL
        SELECT (it->>'k1')::int AS k1, count(*) AS cnt, sum((it->>'val')::int) AS sval
        FROM facts f JOIN scoped s ON s.ent_id = f.ent_id
        CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
        WHERE it->>'tag' = 'b'
        GROUP BY 1
        UNION ALL
        SELECT (it->>'k1')::int AS k1, count(*) AS cnt, sum((it->>'val')::int) AS sval
        FROM facts f JOIN scoped s ON s.ent_id = f.ent_id
        CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
        WHERE it->>'tag' = 'a' AND f.c1 >= 1
        GROUP BY 1
    ) u
    GROUP BY k1
) q;

SELECT pg_stat_force_next_flush();
INSERT INTO scope_scans
SELECT 'after', COALESCE(idx_scan, 0)
FROM pg_stat_user_indexes
WHERE indexrelname = 'facts_scope_a';

DO $$
DECLARE
    d1 int;
    d2 int;
    delta bigint;
    line text;
    is_two_level boolean := false;
    has_scope_route boolean := false;
BEGIN
    SELECT count(*) INTO d1 FROM (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off) t;
    SELECT count(*) INTO d2 FROM (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on) t;
    IF d1 <> 0 OR d2 <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: on-off=% off-on=%', d1, d2;
    END IF;

    FOR line IN
        EXPLAIN (ANALYZE, BUFFERS)
        WITH scoped AS MATERIALIZED (
            SELECT ent_id FROM mem1 WHERE scope_id = 1
            INTERSECT
            SELECT ent_id FROM mem1 WHERE scope_id = 100
        )
        SELECT k1, sum(cnt) AS total_cnt, sum(sval) AS total_val
        FROM (
            SELECT (it->>'k1')::int AS k1, count(*) AS cnt, sum((it->>'val')::int) AS sval
            FROM facts f JOIN scoped s ON s.ent_id = f.ent_id
            CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
            WHERE it->>'tag' = 'a'
            GROUP BY 1
            UNION ALL
            SELECT (it->>'k1')::int AS k1, count(*) AS cnt, sum((it->>'val')::int) AS sval
            FROM facts f JOIN scoped s ON s.ent_id = f.ent_id
            CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
            WHERE it->>'tag' = 'b'
            GROUP BY 1
            UNION ALL
            SELECT (it->>'k1')::int AS k1, count(*) AS cnt, sum((it->>'val')::int) AS sval
            FROM facts f JOIN scoped s ON s.ent_id = f.ent_id
            CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') it
            WHERE it->>'tag' = 'a' AND f.c1 >= 1
            GROUP BY 1
        ) u
        GROUP BY k1
    LOOP
        is_two_level := is_two_level OR (line LIKE '%Custom Scan (Sift Two-Level Aggregate)%');
        has_scope_route := has_scope_route OR (line LIKE '%Scope Route: facts_scope_a%');
    END LOOP;

    IF NOT (is_two_level AND has_scope_route) THEN
        RAISE EXCEPTION 'plan fail: is_two_level=% has_scope_route=%', is_two_level, has_scope_route;
    END IF;

    SELECT (SELECT scans FROM scope_scans WHERE phase = 'after')
         - (SELECT scans FROM scope_scans WHERE phase = 'before') INTO delta;
    IF delta > 1 THEN
        RAISE EXCEPTION 'member scope route re-probed sift_scope: delta=% (expected <= 1)', delta;
    END IF;
    RAISE NOTICE 'member_scope_route_shared_router: ok';
END $$;

DROP TABLE mem1, facts CASCADE;
DROP EXTENSION pg_sift;
