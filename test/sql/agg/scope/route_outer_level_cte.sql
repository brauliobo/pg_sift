-- Outer-level MATERIALIZED CTE referenced from nested arms (ctelevelsup >= 1)
-- must retain plan-time key-based Scope Route and exact EXCEPT ALL parity.
SET sift.test_create_format1 = off;
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '256MB';
SET enable_nestloop = off;

DROP TABLE IF EXISTS mem2, ents, facts CASCADE;

CREATE TABLE ents (
    id      int PRIMARY KEY,
    tag     text NOT NULL
);

CREATE TABLE mem2 (
    k1          int NOT NULL,
    entity_id   int NOT NULL,
    deleted_at  timestamp
);

CREATE TABLE facts (
    id          int NOT NULL,
    entity_id   int NOT NULL,
    ts          date NOT NULL,
    deleted_at  timestamp,
    val         float8 NOT NULL
);

INSERT INTO ents (id, tag)
SELECT g, 't' || (1 + (g % 20))
FROM generate_series(1, 500) AS g;

-- 50 groups x 10 entities; group k1 = 1 holds 5 entities (1% selectivity).
INSERT INTO mem2 (k1, entity_id, deleted_at)
SELECT 1 + ((g - 1) / 10), g, NULL::timestamp
FROM generate_series(1, 500) AS g
WHERE g <= 5 OR g > 10;

INSERT INTO facts (id, entity_id, ts, deleted_at, val)
SELECT
    g,
    1 + ((g - 1) / 160),
    DATE '2025-01-01' + ((g - 1) % 365),
    NULL::timestamp,
    10.0 + (g % 7)
FROM generate_series(1, 80000) AS g; -- 80k rows build multiple granules so outer-level CTE Scope Route pruning is visible

CREATE UNIQUE INDEX mem2_k1_ent_idx ON mem2 (k1, entity_id) WHERE deleted_at IS NULL;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, val)
WITH (key_order = 'entity_id, ts');

CREATE INDEX facts_scope_a ON facts USING sift_scope (entity_id, ts)
WITH (base = facts_col,
      pairs = 'mem2(entity_id, k1) using mem2_k1_ent_idx',
      measures = 'val')
WHERE deleted_at IS NULL;

VACUUM ANALYZE ents, mem2, facts;

CREATE OR REPLACE FUNCTION pg_temp.explain_sift(sql_text text)
RETURNS SETOF text LANGUAGE plpgsql AS $$
BEGIN
    RETURN QUERY EXECUTE 'EXPLAIN (SIFT) ' || sql_text;
END;
$$;

DO $$
DECLARE
    q_lvl0 text := $q$
        WITH ents_cte AS MATERIALIZED (
            SELECT DISTINCT e.id, e.tag
            FROM ents e
            WHERE e.id IN (SELECT entity_id FROM mem2 WHERE deleted_at IS NULL AND k1 = 1)
        )
        SELECT e.tag, count(DISTINCT f.id) AS cnt, round(avg(f.val)::numeric, 6) AS avg_v
        FROM facts f
        JOIN ents_cte e ON e.id = f.entity_id
        WHERE f.deleted_at IS NULL
          AND f.ts >= DATE '2025-01-15' AND f.ts <= DATE '2025-11-15'
        GROUP BY 1
        ORDER BY 1
    $q$;

    q_lvl1 text := $q$
        WITH ents_cte AS MATERIALIZED (
            SELECT DISTINCT e.id, e.tag
            FROM ents e
            WHERE e.id IN (SELECT entity_id FROM mem2 WHERE deleted_at IS NULL AND k1 = 1)
        ),
        arm1 AS (
            SELECT 'a1'::text AS arm, e.tag, count(DISTINCT f.id) AS cnt, round(avg(f.val)::numeric, 6) AS avg_v
            FROM facts f
            JOIN ents_cte e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= DATE '2025-07-01' AND f.ts <= DATE '2025-09-30'
            GROUP BY 2
        ),
        arm2 AS (
            SELECT 'a2'::text AS arm, e.tag, count(DISTINCT f.id) AS cnt, round(avg(f.val)::numeric, 6) AS avg_v
            FROM facts f
            JOIN ents_cte e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= DATE '2025-01-01' AND f.ts <= DATE '2025-03-31'
            GROUP BY 2
        )
        SELECT * FROM arm1 UNION ALL SELECT * FROM arm2
        ORDER BY 1, 2
    $q$;

    diff_cnt int;
    p0       text;
    p1       text;
    has_sift_explain bool := current_setting('server_version_num')::int >= 180000;
BEGIN
    DROP TABLE IF EXISTS pg_temp.r_off, pg_temp.r_on;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE r_off AS ' || q_lvl1;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE r_on AS ' || q_lvl1;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM pg_temp.r_off EXCEPT ALL SELECT * FROM pg_temp.r_on)
        UNION ALL
        (SELECT * FROM pg_temp.r_on EXCEPT ALL SELECT * FROM pg_temp.r_off)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: % diff rows', diff_cnt;
    END IF;
    IF (SELECT count(*) FROM pg_temp.r_on) = 0 THEN
        RAISE EXCEPTION 'expected non-empty result set';
    END IF;

    IF has_sift_explain THEN
        SELECT string_agg(line, E'\n') INTO p0 FROM pg_temp.explain_sift(q_lvl0) AS line;
        SELECT string_agg(line, E'\n') INTO p1 FROM pg_temp.explain_sift(q_lvl1) AS line;

        IF position('CTE Scan on ents_cte' IN p0) = 0 OR
           position('Scope Route: facts_scope_a' IN p0) = 0 THEN
            RAISE EXCEPTION 'control (ctelevelsup=0) missing CTE Scan or Scope Route:%', E'\n' || p0;
        END IF;
        IF position('Custom Scan (Sift Aggregate)' IN p1) = 0 OR
           position('CTE Scan on ents_cte' IN p1) = 0 THEN
            RAISE EXCEPTION 'nested (ctelevelsup=1) missing Sift Aggregate or CTE Scan:%', E'\n' || p1;
        END IF;
        IF position('Scope Route: facts_scope_a' IN p1) = 0 THEN
            RAISE EXCEPTION 'nested (ctelevelsup=1) lost plan-time Scope Route: facts_scope_a:%', E'\n' || p1;
        END IF;
    END IF;
END;
$$;

DROP TABLE IF EXISTS mem2, ents, facts CASCADE;
DROP EXTENSION pg_sift;
