-- Regression test: when a query has two scope memberships on the same member
-- column (one broad scope and one narrow scope), scope routing attaches the
-- most selective scope route regardless of SQL clause order.

SET sift.test_create_format1 = off;
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '256MB';

DROP TABLE IF EXISTS maps, mem2, mem1, facts CASCADE;

CREATE TABLE mem1 (
    k1          int NOT NULL,
    mid         int NOT NULL,
    deleted_at  timestamp
);

CREATE TABLE mem2 (
    k2          int NOT NULL,
    mid         int,
    k1          int,
    deleted_at  timestamp
);

CREATE TABLE maps (
    src_id  int NOT NULL,
    src_key text NOT NULL,
    tag     text NOT NULL
);

CREATE TABLE facts (
    id          int NOT NULL,
    mid         int NOT NULL,
    src_id      int NOT NULL,
    ts          date NOT NULL,
    deleted_at  timestamp,
    doc         jsonb NOT NULL
);

-- 100 members across 120,000 rows; k1=1 holds 2 widely-spaced members (1 and 51)
-- so zone maps cannot prune between them and only Scope Route prunes the rest.
INSERT INTO mem1 (k1, mid, deleted_at)
SELECT 1 + ((e - 1) % 50), e, NULL::timestamp
FROM generate_series(1, 100) AS e;

-- k2=100 links to 45 groups (90 of 100 members). Extra small k2 keys cause
-- the planner to underestimate the union dimension relative to mem1.
INSERT INTO mem2 (k2, mid, k1, deleted_at)
SELECT 100, NULL::int, g, NULL::timestamp
FROM generate_series(1, 45) AS g
UNION ALL
SELECT 200 + g, g, NULL::int, NULL::timestamp
FROM generate_series(1, 40) AS g;

INSERT INTO maps (src_id, src_key, tag)
VALUES (1, 'a', 'c1'), (1, 'b', 'c2');

-- 120,000 rows produce ~30 granules so the narrow scope (2%) keeps only a few
-- granules via Scope Route while the broad scope (90%) exceeds the 60% share cap.
INSERT INTO facts (id, mid, src_id, ts, deleted_at, doc)
SELECT
    g,
    1 + ((g - 1) % 100),
    1,
    DATE '2025-01-01' + ((g - 1) / 100) % 365,
    NULL::timestamp,
    jsonb_build_object('a', 8.0, 'b', 7.0)
FROM generate_series(1, 120000) AS g; -- ~30 granules to separate 2% vs 90% scope share

CREATE UNIQUE INDEX mem1_active_idx ON mem1 (k1, mid) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX mem2_mid_active_idx ON mem2 (k2, mid) WHERE deleted_at IS NULL AND mid IS NOT NULL;
CREATE UNIQUE INDEX mem2_k1_active_idx ON mem2 (k2, k1) WHERE deleted_at IS NULL AND k1 IS NOT NULL;

SET client_min_messages = warning;
CREATE INDEX facts_col ON facts USING sift_col (id, mid, src_id, ts, deleted_at, doc)
WITH (key_order = 'mid, ts', paths = 'doc.* float8', track_changes = id);

CREATE INDEX facts_scope_a ON facts USING sift_scope (mid, ts)
WITH (
    base = facts_col,
    pairs = 'mem1(mid, k1) using mem1_active_idx',
    dims = 'src_id',
    measures = 'doc.*: [6.0, 8.0]'
)
WHERE (deleted_at IS NULL);

CREATE INDEX facts_scope_b ON facts USING sift_scope (mid, ts)
WITH (
    base = facts_col,
    pairs = 'mem2(mid, k2) using mem2_mid_active_idx | mem2(k1, k2) using mem2_k1_active_idx via mem1(k1, mid) using mem1_active_idx',
    dims = 'src_id',
    measures = 'doc.*: [6.0, 8.0]'
)
WHERE (deleted_at IS NULL);

VACUUM ANALYZE mem1, mem2, maps, facts;
RESET client_min_messages;

CREATE OR REPLACE FUNCTION pg_temp.explain_lines(sql_text text)
RETURNS SETOF text LANGUAGE plpgsql AS $$
BEGIN
    IF current_setting('server_version_num')::int >= 180000 THEN
        RETURN QUERY EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT) ' || sql_text;
    END IF;
END;
$$;

DO $$
DECLARE
    narrow_only_sql text := $q$
        SELECT coalesce(m.tag, r.key) AS k1,
               count(DISTINCT f.id) AS cnt,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS val
        FROM facts f
        CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
        LEFT JOIN maps m ON m.src_id = f.src_id AND m.src_key = r.key
        WHERE f.deleted_at IS NULL
          AND f.ts >= DATE '2025-01-01' AND f.ts <= DATE '2025-12-31'
          AND f.mid IN (SELECT mid FROM mem1 WHERE deleted_at IS NULL AND k1 = 1)
        GROUP BY 1
        ORDER BY 1
    $q$;
    broad_first_sql text := $q$
        SELECT coalesce(m.tag, r.key) AS k1,
               count(DISTINCT f.id) AS cnt,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS val
        FROM facts f
        CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
        LEFT JOIN maps m ON m.src_id = f.src_id AND m.src_key = r.key
        WHERE f.deleted_at IS NULL
          AND f.ts >= DATE '2025-01-01' AND f.ts <= DATE '2025-12-31'
          AND f.mid IN (
              SELECT mid FROM mem2 WHERE deleted_at IS NULL AND k2 = 100 AND mid IS NOT NULL
              UNION
              SELECT m1.mid FROM mem2 m2 JOIN mem1 m1 ON m1.k1 = m2.k1 AND m1.deleted_at IS NULL
              WHERE m2.deleted_at IS NULL AND m2.k2 = 100
          )
          AND f.mid IN (SELECT mid FROM mem1 WHERE deleted_at IS NULL AND k1 = 1)
        GROUP BY 1
        ORDER BY 1
    $q$;
    narrow_first_sql text := $q$
        SELECT coalesce(m.tag, r.key) AS k1,
               count(DISTINCT f.id) AS cnt,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS val
        FROM facts f
        CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
        LEFT JOIN maps m ON m.src_id = f.src_id AND m.src_key = r.key
        WHERE f.deleted_at IS NULL
          AND f.ts >= DATE '2025-01-01' AND f.ts <= DATE '2025-12-31'
          AND f.mid IN (SELECT mid FROM mem1 WHERE deleted_at IS NULL AND k1 = 1)
          AND f.mid IN (
              SELECT mid FROM mem2 WHERE deleted_at IS NULL AND k2 = 100 AND mid IS NOT NULL
              UNION
              SELECT m1.mid FROM mem2 m2 JOIN mem1 m1 ON m1.k1 = m2.k1 AND m1.deleted_at IS NULL
              WHERE m2.deleted_at IS NULL AND m2.k2 = 100
          )
        GROUP BY 1
        ORDER BY 1
    $q$;
    check_sift  bool := current_setting('server_version_num')::int >= 180000;
    label       text;
    qtext       text;
    plan_text   text;
    off_rows    jsonb;
    on_rows     jsonb;
    diag        text;
BEGIN
    IF check_sift THEN
        SELECT string_agg(line, E'\n') INTO plan_text FROM pg_temp.explain_lines(narrow_only_sql) AS line;
        IF position('Scope Route: facts_scope_a' IN plan_text) = 0
           OR position('Scope Granules Kept:' IN plan_text) = 0 THEN
            RAISE EXCEPTION 'PRECONDITION FAIL: narrow control did not route via facts_scope_a:%', E'\n' || plan_text;
        END IF;
        RAISE NOTICE 'narrow_only: ok';
    END IF;

    FOR label, qtext IN
        SELECT * FROM (VALUES
            ('broad_first', broad_first_sql),
            ('narrow_first', narrow_first_sql)
        ) AS v(label, qtext)
    LOOP
        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
        EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', qtext) INTO off_rows;

        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
        EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', qtext) INTO on_rows;

        IF off_rows IS DISTINCT FROM on_rows THEN
            RAISE EXCEPTION '[%] parity mismatch: off=% on=%', label, off_rows, on_rows;
        END IF;

        IF check_sift THEN
            SELECT string_agg(line, E'\n') INTO plan_text FROM pg_temp.explain_lines(qtext) AS line;
            IF position('Scope Route: facts_scope_a' IN plan_text) = 0
               OR position('Scope Granules Kept:' IN plan_text) = 0 THEN
                SELECT string_agg(l, E'\n')
                INTO diag
                FROM unnest(string_to_array(plan_text, E'\n')) AS l
                WHERE l ~ '(Custom Scan|Scope Route|Scope Granules|Granules:)';
                RAISE EXCEPTION '[%] FAIL: expected Scope Route: facts_scope_a with Scope Granules Kept, got:%',
                    label, E'\n' || coalesce(diag, plan_text);
            END IF;
        END IF;

        RAISE NOTICE '%: ok', label;
    END LOOP;
END;
$$;

DROP TABLE maps, mem2, mem1, facts CASCADE;
DROP EXTENSION pg_sift;
