-- Direct dual-scope map expansion must not execute the broad 2-leg UNION
-- HashAggregate subplan; narrow-driven union semi-probe handles it even when
-- outer_expr is not in the join tlist and pair btree keys are reversed.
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

CREATE TABLE facts (
    id int PRIMARY KEY,
    ent_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    m jsonb
) WITH (autovacuum_enabled = false);
CREATE TABLE mem1 (
    id serial PRIMARY KEY,
    s_id int NOT NULL,
    ent_id int,
    g_id int,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE TABLE mem2 (
    id serial PRIMARY KEY,
    g_id int NOT NULL,
    ent_id int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT i, ((i - 1) % 2000) + 1, date '2026-08-01' + ((i % 60)::int), NULL,
       jsonb_build_object('a', 5.0 + (i % 5), 'b', 7.0 + (i % 3))
FROM generate_series(1, 40000) i;

INSERT INTO mem1(s_id, g_id) SELECT 100, g FROM generate_series(1, 20) g;
INSERT INTO mem2(g_id, ent_id)
SELECT g, ((g - 1) * 1000) + m
FROM generate_series(1, 20) g, generate_series(1, 1000) m
WHERE g > 1;
INSERT INTO mem2(g_id, ent_id) SELECT 1, m FROM generate_series(1, 100) m;

CREATE INDEX mem1_s_ent ON mem1(s_id, ent_id) WHERE deleted_at IS NULL AND ent_id IS NOT NULL;
CREATE INDEX mem1_s_g   ON mem1(s_id, g_id)   WHERE deleted_at IS NULL AND g_id IS NOT NULL;
CREATE INDEX mem2_g_ent ON mem2(g_id, ent_id) WHERE deleted_at IS NULL;
CREATE INDEX mem2_ent_g ON mem2(ent_id, g_id) WHERE deleted_at IS NULL;

CREATE INDEX mem1_j1 ON mem1 USING sift_col (ent_id, s_id) WITH (track_changes = ctid) WHERE deleted_at IS NULL;
CREATE INDEX mem1_j2 ON mem1 USING sift_col (g_id, s_id)   WITH (track_changes = ctid) WHERE deleted_at IS NULL;
CREATE INDEX mem2_j  ON mem2 USING sift_col (ent_id, g_id) WITH (track_changes = ctid) WHERE deleted_at IS NULL;

CREATE INDEX facts_col ON facts USING sift_col (ent_id, ts, id, deleted_at, m) WITH (track_changes = id);
CREATE INDEX facts_scope_a ON facts USING sift_scope (ent_id, ts)
    WITH (base = facts_col, pairs = 'mem2(ent_id, g_id) using mem2_g_ent')
    WHERE deleted_at IS NULL;
CREATE INDEX facts_scope_b ON facts USING sift_scope (ent_id, ts)
    WITH (base = facts_col, pairs = 'mem1(ent_id, s_id) using mem1_s_ent | mem1(g_id, s_id) using mem1_s_g via mem2(g_id, ent_id) using mem2_g_ent')
    WHERE deleted_at IS NULL;

VACUUM ANALYZE facts, mem1, mem2;
SELECT (sift.maintain('facts_col'::regclass)).status AS st_col;
SELECT (sift.maintain('facts_scope_a'::regclass)).status AS st_a;
SELECT (sift.maintain('facts_scope_b'::regclass)).status AS st_b;

DO $$
DECLARE
    q_single text := $q$
        SELECT r.key, avg((r.value #>> '{}')::float), count(DISTINCT id)
        FROM facts
        CROSS JOIN LATERAL jsonb_each(facts.m) AS r(key, value)
        WHERE deleted_at IS NULL AND ts BETWEEN '2026-08-15' AND '2026-09-14'
          AND ent_id IN (
            SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND s_id = 100 AND ent_id IS NOT NULL
            UNION
            SELECT m2.ent_id FROM mem1 m1 JOIN mem2 m2 ON m2.g_id = m1.g_id AND m2.deleted_at IS NULL
            WHERE m1.deleted_at IS NULL AND m1.s_id = 100
          )
          AND ent_id IN (SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND g_id = 1)
        GROUP BY 1
    $q$;
    q_two_period text := $q$
        WITH base AS NOT MATERIALIZED (
          SELECT id, ent_id, m, 'p1'::text AS per FROM facts
          WHERE deleted_at IS NULL AND ts BETWEEN '2026-08-15' AND '2026-09-14'
            AND ent_id IN (
              SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND s_id = 100 AND ent_id IS NOT NULL
              UNION
              SELECT m2.ent_id FROM mem1 m1 JOIN mem2 m2 ON m2.g_id = m1.g_id AND m2.deleted_at IS NULL
              WHERE m1.deleted_at IS NULL AND m1.s_id = 100
            )
            AND ent_id IN (SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND g_id = 1)
          UNION ALL
          SELECT id, ent_id, m, 'p2'::text AS per FROM facts
          WHERE deleted_at IS NULL AND ts BETWEEN '2026-08-01' AND '2026-08-14'
            AND ent_id IN (
              SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND s_id = 100 AND ent_id IS NOT NULL
              UNION
              SELECT m2.ent_id FROM mem1 m1 JOIN mem2 m2 ON m2.g_id = m1.g_id AND m2.deleted_at IS NULL
              WHERE m1.deleted_at IS NULL AND m1.s_id = 100
            )
            AND ent_id IN (SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND g_id = 1)
        )
        SELECT per, r.key, avg((r.value #>> '{}')::float), count(DISTINCT id)
        FROM base CROSS JOIN LATERAL jsonb_each(base.m) AS r(key, value)
        GROUP BY 1, 2
    $q$;
    explain_opts text := CASE
        WHEN current_setting('server_version_num')::int >= 180000 THEN 'ANALYZE, SIFT, FORMAT JSON'
        ELSE 'ANALYZE, FORMAT JSON'
    END;
    pj jsonb;
    broad_rows bigint;
    diff_cnt bigint;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off';
    EXECUTE 'CREATE TEMP TABLE exp1 ON COMMIT DROP AS ' || q_single;
    EXECUTE 'SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on';
    EXECUTE 'CREATE TEMP TABLE act1 ON COMMIT DROP AS ' || q_single;
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM exp1 EXCEPT ALL SELECT * FROM act1)
        UNION ALL
        (SELECT * FROM act1 EXCEPT ALL SELECT * FROM exp1)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch on single-period dual-scope query: diff=%', diff_cnt;
    END IF;

    EXECUTE format('EXPLAIN (%s) %s', explain_opts, q_single) INTO pj;
    WITH RECURSIVE nodes(n) AS (
        SELECT pj->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, jsonb_array_elements(coalesce(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT coalesce(max((n->>'Actual Rows')::numeric::bigint), 0) INTO broad_rows
    FROM nodes
    WHERE n->>'Node Type' = 'Aggregate' AND n->>'Strategy' = 'Hashed' AND (n->>'Actual Loops')::numeric::bigint > 0;
    IF broad_rows > 500 THEN
        RAISE EXCEPTION '[single_period_map_dual_scope] broad UNION HashAggregate executed: actual_rows=%', broad_rows;
    END IF;

    EXECUTE format('EXPLAIN (%s) %s', explain_opts, q_two_period) INTO pj;
    WITH RECURSIVE nodes(n) AS (
        SELECT pj->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, jsonb_array_elements(coalesce(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT coalesce(max((n->>'Actual Rows')::numeric::bigint), 0) INTO broad_rows
    FROM nodes
    WHERE n->>'Node Type' = 'Aggregate' AND n->>'Strategy' = 'Hashed' AND (n->>'Actual Loops')::numeric::bigint > 0;
    IF broad_rows > 500 THEN
        RAISE EXCEPTION '[two_period_map_dual_scope] broad UNION HashAggregate executed: actual_rows=%', broad_rows;
    END IF;
    RAISE NOTICE 'dual-scope union semi-probe ok';
END $$;

DROP TABLE facts, mem1, mem2;
