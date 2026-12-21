-- A 2-period NOT MATERIALIZED UNION ALL over a facts table joined to a
-- MATERIALIZED entity CTE filtered by a 2-leg UNION and a narrow mem2
-- semi-join, expanded via LATERAL jsonb_each and LEFT JOIN maps_m, must
-- choose Sift Scope Union Semi-Probe for the CTE rather than materializing
-- the broad UNION HashAggregate.
\pset format unaligned
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;
SET work_mem = '256MB';
SET TimeZone = 'UTC';

CREATE TABLE ents (
    id int PRIMARY KEY,
    name text NOT NULL,
    d1 text NOT NULL,
    deleted_at timestamptz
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

CREATE TABLE maps_m (
    src_id int NOT NULL,
    raw_k text NOT NULL,
    out_k1 text,
    out_k2 text,
    PRIMARY KEY (src_id, raw_k)
) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
    id int PRIMARY KEY,
    ent_id int NOT NULL,
    src_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc_m jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO ents
SELECT i, 'e' || i, 'd' || (i % 5), NULL
FROM generate_series(1, 3000) i;

INSERT INTO mem1(s_id, g_id)
SELECT 100, g FROM generate_series(1, 50) g;

INSERT INTO mem2(g_id, ent_id)
SELECT g, ((g - 1) * 100) + m
FROM generate_series(1, 50) g, generate_series(1, 1000) m;

INSERT INTO mem2(g_id, ent_id)
SELECT 785, m FROM generate_series(1, 120) m;

INSERT INTO maps_m
SELECT s, k, 'k_' || k, CASE WHEN s % 2 = 0 THEN 'g_' || k ELSE '' END
FROM generate_series(1, 3) s, unnest(ARRAY['a','b','c']) k;

INSERT INTO facts
SELECT i,
       ((i - 1) % 3000) + 1,
       ((i - 1) % 3) + 1,
       CASE WHEN i % 2 = 0
            THEN date '2026-08-01' + ((i % 60)::int)
            ELSE date '2025-08-01' + ((i % 60)::int)
       END,
       NULL,
       jsonb_build_object('a', 5.0 + (i % 5), 'b', 7.0 + (i % 3), 'c', 3.0 + (i % 7))
-- 60k fact rows make the broad UNION HashAggregate cost exceed the indexed scope semi-probe route.
FROM generate_series(1, 60000) i;

CREATE UNIQUE INDEX mem1_ent_s ON mem1(ent_id, s_id) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX mem1_g_s   ON mem1(g_id, s_id)   WHERE deleted_at IS NULL;
CREATE INDEX mem1_s_ent ON mem1(s_id, ent_id) WHERE deleted_at IS NULL AND ent_id IS NOT NULL;
CREATE INDEX mem1_s_g   ON mem1(s_id, g_id)   WHERE deleted_at IS NULL AND g_id IS NOT NULL;
CREATE UNIQUE INDEX mem2_g_ent ON mem2(g_id, ent_id) WHERE deleted_at IS NULL;
CREATE INDEX mem2_ent_g ON mem2(ent_id, g_id) WHERE deleted_at IS NULL;

CREATE INDEX mem1_j1 ON mem1 USING sift_col (ent_id, s_id) WITH (track_changes = ctid) WHERE deleted_at IS NULL;
CREATE INDEX mem1_j2 ON mem1 USING sift_col (g_id, s_id)   WITH (track_changes = ctid) WHERE deleted_at IS NULL;
CREATE INDEX mem2_j  ON mem2 USING sift_col (ent_id, g_id) WITH (track_changes = ctid) WHERE deleted_at IS NULL;

CREATE INDEX facts_col ON facts USING sift_col (ent_id, src_id, ts, id, deleted_at, doc_m) WITH (track_changes = id);
CREATE INDEX facts_scope_a ON facts USING sift_scope (ent_id, ts)
    WITH (base = facts_col, pairs = 'mem2(ent_id, g_id) using mem2_g_ent')
    WHERE deleted_at IS NULL;
CREATE INDEX facts_scope_b ON facts USING sift_scope (ent_id, ts)
    WITH (base = facts_col, pairs = 'mem1(ent_id, s_id) using mem1_ent_s | mem1(g_id, s_id) using mem1_g_s via mem2(g_id, ent_id) using mem2_g_ent')
    WHERE deleted_at IS NULL;

VACUUM ANALYZE ents, mem1, mem2, maps_m, facts;
SELECT (sift.maintain('facts_col'::regclass)).status AS st_col;
SELECT (sift.maintain('facts_scope_a'::regclass)).status AS st_a;
SELECT (sift.maintain('facts_scope_b'::regclass)).status AS st_b;

DO $$
DECLARE
    plan_txt text;
BEGIN
    FOR plan_txt IN
        EXECUTE $q$
            EXPLAIN (COSTS OFF)
            WITH ents_cte AS MATERIALIZED (
                SELECT ents.*, jsonb_build_object('id', ents.id, 'name', ents.name) AS perset, 'base' AS set_tag
                FROM ents
                WHERE ents.id IN (
                    SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND s_id = 100 AND ent_id IS NOT NULL
                    UNION
                    SELECT m2.ent_id FROM mem1 m1 JOIN mem2 m2 ON m2.g_id = m1.g_id AND m2.deleted_at IS NULL
                    WHERE m1.deleted_at IS NULL AND m1.s_id = 100
                )
                AND ents.id IN (
                    SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND g_id = 785
                )
            ),
            f_union AS NOT MATERIALIZED (
                SELECT f.id, f.ent_id, f.src_id, f.doc_m, 'p1'::text AS bucket_period,
                       jsonb_build_object('d', ents_cte.d1) AS dim
                FROM facts f
                JOIN ents_cte ON ents_cte.id = f.ent_id
                WHERE f.deleted_at IS NULL AND f.ts BETWEEN '2026-08-15' AND '2026-09-14'
                UNION ALL
                SELECT f.id, f.ent_id, f.src_id, f.doc_m, 'p2'::text AS bucket_period,
                       jsonb_build_object('d', ents_cte.d1) AS dim
                FROM facts f
                JOIN ents_cte ON ents_cte.id = f.ent_id
                WHERE f.deleted_at IS NULL AND f.ts BETWEEN '2025-08-15' AND '2025-09-14'
            ),
            parsed AS (
                SELECT f_union.*,
                       coalesce(m.out_k1, split_part(r.key, '_', 1)) AS k1,
                       nullif(m.out_k2, '') AS k2,
                       (r.value #>> '{}')::float8 AS v
                FROM f_union
                CROSS JOIN LATERAL jsonb_each(f_union.doc_m) r(key, value)
                LEFT JOIN maps_m m ON m.src_id = f_union.src_id AND m.raw_k = r.key
            )
            SELECT k1, k2, bucket_period, dim,
                   avg(v),
                   count(DISTINCT id),
                   count(DISTINCT ent_id),
                   count(DISTINCT id) FILTER (WHERE v >= 8),
                   count(DISTINCT id) FILTER (WHERE v >= 6 AND v < 8),
                   count(DISTINCT id) FILTER (WHERE v >= 4 AND v < 6),
                   count(DISTINCT id) FILTER (WHERE v < 4)
            FROM parsed
            GROUP BY 1, 2, 3, 4
        $q$
    LOOP
        IF plan_txt LIKE '%Sift Scope Union Semi-Probe%' THEN
            RAISE NOTICE 'ok: chose Sift Scope Union Semi-Probe';
            RETURN;
        END IF;
    END LOOP;
    RAISE EXCEPTION 'expected Sift Scope Union Semi-Probe in plain fallback plan';
END;
$$;
SET sift.enable_agg = off;
DO $$
DECLARE
    plan_txt text;
BEGIN
    FOR plan_txt IN
        EXECUTE $q$
            EXPLAIN (COSTS OFF)
            WITH ents_cte AS MATERIALIZED (
                SELECT e.*
                FROM ents e
                WHERE e.id IN (
                    SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND s_id = 100 AND ent_id IS NOT NULL
                    UNION
                    SELECT m2.ent_id FROM mem1 m1 JOIN mem2 m2 ON m2.g_id = m1.g_id AND m2.deleted_at IS NULL
                    WHERE m1.deleted_at IS NULL AND m1.s_id = 100
                )
                AND e.id IN (
                    SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND g_id = 785
                )
            )
            SELECT * FROM ents_cte
        $q$
    LOOP
        IF plan_txt LIKE '%Sift Scope Union Semi-Probe%' THEN
            RAISE EXCEPTION 'unexpected Sift Scope Union Semi-Probe with sift.enable_agg = off';
        END IF;
    END LOOP;
END;
$$;
RESET sift.enable_agg;
DROP TABLE facts, maps_m, mem2, mem1, ents CASCADE;
DROP EXTENSION pg_sift;
