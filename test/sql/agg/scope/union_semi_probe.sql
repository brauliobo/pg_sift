-- Narrow-driven semi-probe for IN (2-leg UNION) inside a MATERIALIZED CTE:
-- When outer.id IN (broad 2-leg UNION) AND outer.id IN (narrow semi-join),
-- PostgreSQL cannot push outer keys through SetOperationStmt(SETOP_UNION), so
-- it materializes the full 25,000-row Append+HashAggregate just to intersect
-- with 50 surviving rows. With a matching sift_scope, a narrow-driven
-- semi-probe checks only the surviving outer keys.
SET sift.test_create_format1 = off;
\pset format unaligned
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;
SET work_mem = '256MB';
SET TimeZone = 'UTC';

CREATE TABLE usp_ents (
    id      int PRIMARY KEY,
    kind    text NOT NULL,
    tag     text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE usp_mem2 (
    k1          int NOT NULL,
    entity_id   int NOT NULL,
    deleted_at  timestamp
) WITH (autovacuum_enabled = false);

CREATE TABLE usp_mem1 (
    k2          int NOT NULL,
    entity_id   int,
    k1          int,
    deleted_at  timestamp
) WITH (autovacuum_enabled = false);

CREATE TABLE usp_facts (
    id          int NOT NULL,
    entity_id   int NOT NULL,
    ts          date NOT NULL,
    deleted_at  timestamp,
    val         float8 NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO usp_ents (id, kind, tag)
SELECT g, 'k' || (1 + (g % 3)), 't' || (1 + (g % 10))
FROM generate_series(1, 950) AS g
UNION ALL
SELECT 20000 + g, 'k1', 't1'
FROM generate_series(1, 50) AS g;

INSERT INTO usp_mem2 (k1, entity_id, deleted_at)
SELECT g, ((g - 1) * 500) + e, NULL::timestamp
FROM generate_series(1, 50) AS g,
     generate_series(1, 500) AS e
UNION ALL
SELECT 99, e, NULL::timestamp
FROM generate_series(1, 40) AS e
UNION ALL
SELECT 99, 20000 + e, NULL::timestamp
FROM generate_series(1, 10) AS e
UNION ALL
SELECT 99, 50000 + e, NULL::timestamp
FROM generate_series(1, 500) AS e;

INSERT INTO usp_mem1 (k2, entity_id, k1, deleted_at)
SELECT 100, NULL::int, g, NULL::timestamp
FROM generate_series(1, 50) AS g
UNION ALL
SELECT 1000 + g, g, NULL::int, NULL::timestamp
FROM generate_series(1, 2000) AS g;

INSERT INTO usp_facts (id, entity_id, ts, deleted_at, val)
SELECT
    g,
    CASE WHEN g <= 1000 THEN 20001 + ((g - 1) % 50) ELSE 1 + ((g - 1) % 950) END,
    DATE '2025-01-01' + ((g - 1) % 365),
    NULL::timestamp,
    10.0 + (g % 5)
FROM generate_series(1, 30000) AS g;

CREATE UNIQUE INDEX usp_mem2_k1_ent_idx ON usp_mem2 (k1, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX usp_mem2_ent_k1_idx ON usp_mem2 (entity_id, k1) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX usp_mem1_ent_k2_idx ON usp_mem1 (entity_id, k2) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX usp_mem1_k1_k2_idx ON usp_mem1 (k1, k2) WHERE deleted_at IS NULL;
CREATE INDEX usp_mem1_k2_idx ON usp_mem1 (k2) WHERE deleted_at IS NULL;

CREATE INDEX usp_ents_col ON usp_ents USING sift_col (id, kind, tag);
CREATE INDEX usp_facts_col ON usp_facts USING sift_col (id, entity_id, ts, deleted_at, val)
WITH (key_order = 'entity_id, ts');

CREATE INDEX usp_facts_scope_a ON usp_facts USING sift_scope (entity_id, ts)
WITH (base = usp_facts_col,
      pairs = 'usp_mem2(entity_id, k1) using usp_mem2_k1_ent_idx',
      measures = 'val')
WHERE deleted_at IS NULL;

CREATE INDEX usp_facts_scope_b ON usp_facts USING sift_scope (entity_id, ts)
WITH (base = usp_facts_col,
      pairs = 'usp_mem1(entity_id, k2) using usp_mem1_ent_k2_idx | usp_mem1(k1, k2) using usp_mem1_k1_k2_idx via usp_mem2(k1, entity_id) using usp_mem2_k1_ent_idx',
      measures = 'val')
WHERE deleted_at IS NULL;

VACUUM ANALYZE usp_ents, usp_mem2, usp_mem1, usp_facts;

CREATE OR REPLACE FUNCTION pg_temp.usp_explain(sql_text text)
RETURNS SETOF text LANGUAGE plpgsql AS $$
BEGIN
    IF current_setting('server_version_num')::int >= 180000 THEN
        RETURN QUERY EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT) ' || sql_text;
    ELSE
        RETURN QUERY EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) ' || sql_text;
    END IF;
END;
$$;

DO $$
DECLARE
    q text := $q$
        WITH ents_cte AS MATERIALIZED (
            SELECT e.id, e.kind, e.tag
            FROM usp_ents e
            WHERE e.id IN (
                SELECT m1.entity_id FROM usp_mem1 m1
                WHERE m1.deleted_at IS NULL AND m1.k2 = 100 AND m1.entity_id IS NOT NULL
                UNION
                SELECT m2.entity_id FROM usp_mem1 m1
                JOIN usp_mem2 m2 ON m2.k1 = m1.k1 AND m2.deleted_at IS NULL
                WHERE m1.deleted_at IS NULL AND m1.k2 = 100
            )
            AND e.id IN (
                SELECT entity_id FROM usp_mem2
                WHERE deleted_at IS NULL AND k1 = 99
            )
        ),
        arms AS (
            SELECT e.tag, 'cur'::text AS period, count(*) AS cnt, round(avg(f.val)::numeric, 6) AS avg_v
            FROM usp_facts f
            JOIN ents_cte e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= DATE '2025-07-01' AND f.ts <= DATE '2025-09-30'
            GROUP BY 1
            UNION ALL
            SELECT e.tag, 'prev'::text AS period, count(*) AS cnt, round(avg(f.val)::numeric, 6) AS avg_v
            FROM usp_facts f
            JOIN ents_cte e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= DATE '2025-01-01' AND f.ts <= DATE '2025-03-31'
            GROUP BY 1
        )
        SELECT * FROM arms ORDER BY 1, 2
    $q$;
    diff_cnt     int;
    plan_txt     text;
    max_union_r  numeric := 0;
    m            text[];
    diag         text;
BEGIN
    DROP TABLE IF EXISTS pg_temp.r_off, pg_temp.r_on;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE r_off AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE r_on AS ' || q;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM pg_temp.r_off EXCEPT ALL SELECT * FROM pg_temp.r_on)
        UNION ALL
        (SELECT * FROM pg_temp.r_on EXCEPT ALL SELECT * FROM pg_temp.r_off)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'pre-DML parity mismatch: % diff rows', diff_cnt;
    END IF;
    IF (SELECT count(*) FROM pg_temp.r_on) = 0 THEN
        RAISE EXCEPTION 'expected non-empty result set';
    END IF;

    SELECT string_agg(line, E'\n') INTO plan_txt FROM pg_temp.usp_explain(q) AS line;

    INSERT INTO usp_mem1 (k2, entity_id, k1, deleted_at) VALUES (100, 20001, NULL, NULL);
    DROP TABLE IF EXISTS pg_temp.r_off, pg_temp.r_on;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE r_off AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE r_on AS ' || q;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM pg_temp.r_off EXCEPT ALL SELECT * FROM pg_temp.r_on)
        UNION ALL
        (SELECT * FROM pg_temp.r_on EXCEPT ALL SELECT * FROM pg_temp.r_off)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'post-DML parity mismatch: % diff rows', diff_cnt;
    END IF;

    FOR m IN
        SELECT regexp_matches(plan_txt, '(HashAggregate|Unique|Append)[^\n]*actual time=[0-9.]+..[0-9.]+ rows=([0-9.]+)', 'g')
    LOOP
        IF m[2]::numeric > max_union_r THEN
            max_union_r := m[2]::numeric;
        END IF;
    END LOOP;

    IF max_union_r > 1000 THEN
        SELECT string_agg(l, E'\n') INTO diag
        FROM unnest(string_to_array(plan_txt, E'\n')) AS l
        WHERE l ~ '(CTE ents_cte|Hash Join|Merge Semi|HashAggregate|Unique|Append|Buffers:|Execution Time:)';
        RAISE EXCEPTION 'CTE ents_cte materialized % rows in 2-leg UNION: %', max_union_r, coalesce(diag, plan_txt);
    END IF;

    RAISE NOTICE 'PASS: parity ok (pre+post DML) and 25k-row UNION avoided (max_union_rows=%)', max_union_r;
END;
$$;

DROP TABLE usp_facts, usp_ents, usp_mem1, usp_mem2;
