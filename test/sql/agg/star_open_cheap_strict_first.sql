-- Star-join dimension open order and empty strict-dim short-circuit.
-- Uses abstract names only (k1, k2, tag, val, facts, members, groups, maps).

\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '256MB';

SELECT current_setting('server_version_num')::int >= 180000 AS is_pg18 \gset

DROP TABLE IF EXISTS maps, groups, members, facts CASCADE;

CREATE TABLE members (
    k1         int NOT NULL,
    entity_id  int NOT NULL,
    deleted_at timestamp
);

CREATE TABLE groups (
    k2         int NOT NULL,
    entity_id  int,
    k1         int,
    deleted_at timestamp
);

CREATE TABLE maps (
    src_id  int NOT NULL,
    src_key text NOT NULL,
    tag     text NOT NULL
);

CREATE TABLE facts (
    id         int NOT NULL,
    entity_id  int NOT NULL,
    src_id     int NOT NULL,
    ts         date NOT NULL,
    deleted_at timestamp,
    doc        jsonb NOT NULL
);

-- 50 active groups x 1,000 entities = 50,000 active rows;
-- k1 = 999 has 3,000 soft-deleted rows so the planner estimates ~2,800 rows
-- (keeping it as a separate semi-join dim), yet at runtime it yields 0 rows.
INSERT INTO members (k1, entity_id, deleted_at)
SELECT g, ((g - 1) * 1000) + e, NULL::timestamp
FROM generate_series(1, 50) AS g,
     generate_series(1, 1000) AS e
UNION ALL
SELECT 999, e, TIMESTAMP '2025-01-01'
FROM generate_series(1, 3000) AS e;

-- k2 = 100 links to all 50 groups (50,000 rows via groups JOIN members + HashAggregate).
INSERT INTO groups (k2, entity_id, k1, deleted_at)
SELECT 100, NULL::int, g, NULL::timestamp
FROM generate_series(1, 50) AS g
UNION ALL
SELECT 1000 + g, g, NULL::int, NULL::timestamp
FROM generate_series(1, 2000) AS g;

INSERT INTO maps (src_id, src_key, tag)
VALUES (1, 'a', 'c1'), (1, 'b', 'c2');

-- 100,000 fact rows are needed so the planner keeps the 50,000-row HashAggregate dim
-- far more expensive than the empty semi-join dim (cost ~1,470 vs ~82).
INSERT INTO facts (id, entity_id, src_id, ts, deleted_at, doc)
SELECT
    g,
    1 + ((g - 1) % 50000),
    1,
    DATE '2025-01-01' + ((g - 1) % 365),
    NULL::timestamp,
    jsonb_build_object('a', 8.0, 'b', 7.0)
FROM generate_series(1, 100000) AS g; -- 100k facts make star-join dimension open order and strict short-circuit measurable

CREATE UNIQUE INDEX members_k1_ent_idx ON members (k1, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX groups_k2_idx ON groups (k2) WHERE deleted_at IS NULL;

SET client_min_messages = warning;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, src_id, ts, deleted_at, doc)
WITH (key_order = 'entity_id, ts', paths = 'doc.* float8');
RESET client_min_messages;

VACUUM ANALYZE members, groups, maps, facts;

-- 1. Empty strict dim short-circuits in BOTH predicate orders (parity + Lookup Work 0).
CREATE OR REPLACE FUNCTION pg_temp.explain_sift(sql_text text)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    res text;
BEGIN
    SELECT string_agg(line, E'\n') INTO res
    FROM (SELECT unnest(ARRAY(SELECT l FROM pg_temp.explain_lines(sql_text) AS l)) AS line) s;
    RETURN res;
END;
$$;

CREATE OR REPLACE FUNCTION pg_temp.explain_lines(sql_text text)
RETURNS SETOF text LANGUAGE plpgsql AS $$
BEGIN
    RETURN QUERY EXECUTE 'EXPLAIN (ANALYZE, SIFT) ' || sql_text;
END;
$$;

\if :is_pg18
DO $$
DECLARE
    q_exp_first text := $q$
        WITH f AS NOT MATERIALIZED (
            SELECT id, entity_id, src_id, doc, 'cur'::text AS period
            FROM facts
            WHERE deleted_at IS NULL
              AND ts >= DATE '2025-07-01' AND ts <= DATE '2025-07-31'
              AND entity_id IN (
                  SELECT entity_id FROM groups WHERE deleted_at IS NULL AND k2 = 100 AND entity_id IS NOT NULL
                  UNION
                  SELECT m.entity_id FROM groups g JOIN members m ON m.k1 = g.k1 AND m.deleted_at IS NULL
                  WHERE g.deleted_at IS NULL AND g.k2 = 100
              )
              AND entity_id IN (SELECT entity_id FROM members WHERE deleted_at IS NULL AND k1 = 999)
        )
        SELECT period,
               coalesce(mp.tag, r.key) AS tag,
               count(DISTINCT f.id) AS cnt,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS val
        FROM f
        CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
        LEFT JOIN maps mp ON mp.src_id = f.src_id AND mp.src_key = r.key
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
    q_cheap_first text := $q$
        WITH f AS NOT MATERIALIZED (
            SELECT id, entity_id, src_id, doc, 'cur'::text AS period
            FROM facts
            WHERE deleted_at IS NULL
              AND ts >= DATE '2025-07-01' AND ts <= DATE '2025-07-31'
              AND entity_id IN (SELECT entity_id FROM members WHERE deleted_at IS NULL AND k1 = 999)
              AND entity_id IN (
                  SELECT entity_id FROM groups WHERE deleted_at IS NULL AND k2 = 100 AND entity_id IS NOT NULL
                  UNION
                  SELECT m.entity_id FROM groups g JOIN members m ON m.k1 = g.k1 AND m.deleted_at IS NULL
                  WHERE g.deleted_at IS NULL AND g.k2 = 100
              )
        )
        SELECT period,
               coalesce(mp.tag, r.key) AS tag,
               count(DISTINCT f.id) AS cnt,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS val
        FROM f
        CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
        LEFT JOIN maps mp ON mp.src_id = f.src_id AND mp.src_key = r.key
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
    off_rows jsonb;
    on_rows  jsonb;
    plan_txt text;
    i        int;
    q        text;
BEGIN
    FOR i IN 1..2 LOOP
        q := CASE WHEN i = 1 THEN q_exp_first ELSE q_cheap_first END;

        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
        EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q) INTO off_rows;

        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
        EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q) INTO on_rows;

        IF off_rows IS DISTINCT FROM on_rows THEN
            RAISE EXCEPTION 'case % parity mismatch: off=% on=%', i, off_rows, on_rows;
        END IF;

        plan_txt := pg_temp.explain_sift(q);
        IF position('Custom Scan (Sift Aggregate)' IN plan_txt) = 0 THEN
            RAISE EXCEPTION 'case % did not use Sift Aggregate: %', i, plan_txt;
        END IF;
        IF position('Lookup Work: 0 rows read' IN plan_txt) = 0 THEN
            RAISE EXCEPTION 'case % expected 0 rows read in Lookup Work:%', i, E'\n' || plan_txt;
        END IF;
        IF position('HashAggregate' IN plan_txt) > 0 AND position('never executed' IN plan_txt) = 0 THEN
            RAISE EXCEPTION 'case % executed HashAggregate despite empty cheap strict dim:%', i, E'\n' || plan_txt;
        END IF;
    END LOOP;
    RAISE NOTICE 'empty strict dim short-circuit OK';
END;
$$;
\endif

-- 2. Non-empty case: exact parity with sift off.
DO $$
DECLARE
    q text := $q$
        WITH f AS NOT MATERIALIZED (
            SELECT id, entity_id, src_id, doc, 'cur'::text AS period
            FROM facts
            WHERE deleted_at IS NULL
              AND ts >= DATE '2025-07-01' AND ts <= DATE '2025-07-31'
              AND entity_id IN (
                  SELECT entity_id FROM groups WHERE deleted_at IS NULL AND k2 = 100 AND entity_id IS NOT NULL
                  UNION
                  SELECT m.entity_id FROM groups g JOIN members m ON m.k1 = g.k1 AND m.deleted_at IS NULL
                  WHERE g.deleted_at IS NULL AND g.k2 = 100
              )
              AND entity_id IN (SELECT entity_id FROM members WHERE deleted_at IS NULL AND k1 = 1)
        )
        SELECT period,
               coalesce(mp.tag, r.key) AS tag,
               count(DISTINCT f.id) AS cnt,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS val
        FROM f
        CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
        LEFT JOIN maps mp ON mp.src_id = f.src_id AND mp.src_key = r.key
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
    off_rows jsonb;
    on_rows  jsonb;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q) INTO off_rows;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q) INTO on_rows;

    IF off_rows IS DISTINCT FROM on_rows THEN
        RAISE EXCEPTION 'non-empty parity mismatch: off=% on=%', off_rows, on_rows;
    END IF;
    RAISE NOTICE 'non-empty parity OK (rows=%)', jsonb_array_length(on_rows);
END;
$$;

-- 3. LEFT JOIN preserving fact rows must NOT short-circuit when the right side is empty.
SELECT f.src_id, coalesce(mp.tag, 'none') AS tag, count(*) AS cnt
FROM facts f
LEFT JOIN maps mp ON mp.src_id = f.src_id AND mp.src_key = 'missing'
WHERE f.deleted_at IS NULL
  AND f.ts >= DATE '2025-07-01' AND f.ts <= DATE '2025-07-05'
GROUP BY 1, 2
ORDER BY 1, 2;

-- 4. Rescan inside a correlated NestLoop: first key is empty (short-circuits), second is non-empty.
SELECT p.k1,
       (SELECT count(DISTINCT f.id)
        FROM facts f
        WHERE f.deleted_at IS NULL
          AND f.ts >= DATE '2025-07-01' AND f.ts <= DATE '2025-07-31'
          AND f.entity_id IN (SELECT entity_id FROM members WHERE deleted_at IS NULL AND k1 = p.k1)
          AND f.entity_id IN (
              SELECT entity_id FROM groups WHERE deleted_at IS NULL AND k2 = 100 AND entity_id IS NOT NULL
              UNION
              SELECT m.entity_id FROM groups g JOIN members m ON m.k1 = g.k1 AND m.deleted_at IS NULL
              WHERE g.deleted_at IS NULL AND g.k2 = 100
          )) AS cnt
FROM (VALUES (999), (1), (999)) AS p(k1)
ORDER BY p.k1;

-- 5. Error order: if the expensive dim's subplan can raise, sift must match plain PG.
DO $$
DECLARE
    q text := $q$
        SELECT count(*) FROM facts
        WHERE deleted_at IS NULL
          AND ts >= DATE '2025-07-01' AND ts <= DATE '2025-07-31'
          AND entity_id IN (
              SELECT entity_id FROM groups WHERE deleted_at IS NULL AND k2 = 100 AND entity_id IS NOT NULL
              UNION
              SELECT m.entity_id / (g.k2 - 100)
              FROM groups g JOIN members m ON m.k1 = g.k1 AND m.deleted_at IS NULL
              WHERE g.deleted_at IS NULL AND g.k2 = 100
          )
          AND entity_id IN (SELECT entity_id FROM members WHERE deleted_at IS NULL AND k1 = 999)
    $q$;
    off_err text := 'OK';
    on_err  text := 'OK';
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    BEGIN
        EXECUTE q;
    EXCEPTION WHEN division_by_zero THEN
        off_err := 'division_by_zero';
    END;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    BEGIN
        EXECUTE q;
    EXCEPTION WHEN division_by_zero THEN
        on_err := 'division_by_zero';
    END;

    IF off_err IS DISTINCT FROM on_err THEN
        RAISE EXCEPTION 'error order mismatch: off=% on=%', off_err, on_err;
    END IF;
    RAISE NOTICE 'error order parity OK (%)', on_err;
END;
$$;

DROP TABLE IF EXISTS maps, groups, members, facts CASCADE;
DROP EXTENSION pg_sift;
