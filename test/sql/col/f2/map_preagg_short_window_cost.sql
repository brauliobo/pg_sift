-- Plan-time map-preagg costing must align with runtime SoA block floors and
-- budget vetoes:
--   1. Short 2-day + 2-day window over key_order='ent_id, dt' must not
--      underprice by_day into beating PG B-tree only to fall back to raw.
--   2. Skewed busy + scattered small entities with high-dim by_day_attrs must
--      not double-scale cell_prune_share/io_share past cube_cost_exceeds_raw.
--   3. Non-calendar-aligned multi-month window with by_month_attrs +
--      by_day_attrs must not price by_month_attrs as 100% covering or strip
--      cube_cost_exceeds_raw in month+day pairing.

\set ON_ERROR_STOP on
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS install_sift \gset
\if :install_sift
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

DROP SCHEMA IF EXISTS map_preagg_short_win CASCADE;
CREATE SCHEMA map_preagg_short_win;
SET search_path = map_preagg_short_win, public;

-- Case 1: 2-day + 2-day short window over key_order = 'ent_id, dt'
CREATE UNLOGGED TABLE ents (id int PRIMARY KEY, tag text NOT NULL);
CREATE UNLOGGED TABLE mem1 (g_id int NOT NULL, ent_id int NOT NULL, PRIMARY KEY (g_id, ent_id));
CREATE UNLOGGED TABLE kmap (src_id int NOT NULL, raw_key text NOT NULL, cat text NOT NULL, PRIMARY KEY (src_id, raw_key));
CREATE UNLOGGED TABLE facts1 (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    src_id int NOT NULL,
    dt date NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO ents SELECT g, CASE WHEN g <= 140 THEN 'A' ELSE 'B' END FROM generate_series(1, 200) g;
INSERT INTO mem1 SELECT 1, g FROM generate_series(1, 120) g;
INSERT INTO kmap
SELECT s, k, split_part(k, '_', 1)
FROM generate_series(1, 3) s
CROSS JOIN (VALUES ('c1_s1'),('c1_s2'),('c2_s1'),('c2_s2'),('c3_s1'),('c3_s2')) v(k);

INSERT INTO facts1
SELECT ((e - 1) * 400 + d)::bigint,
       e,
       1 + ((e + d) % 3),
       DATE '2025-01-01' + (d - 1),
       jsonb_build_object(
           'c1_s1', 5 + ((e + d) % 6),
           'c1_s2', 4 + ((e + d * 2) % 7),
           'c2_s1', 6 + ((e + d * 3) % 5),
           'c2_s2', 3 + ((e + d * 4) % 8),
           'c3_s1', 7 + ((e + d * 5) % 4),
           'c3_s2', 5 + ((e + d * 6) % 6)
       )
FROM generate_series(1, 200) e
CROSS JOIN generate_series(1, 400) d;

CREATE INDEX facts1_ent_dt_bt ON facts1 (ent_id, dt);
CREATE INDEX col1_idx ON facts1 USING sift_col (id, ent_id, src_id, dt, doc)
    WITH (key_order = 'ent_id, dt', paths = 'doc.* float8', preagg = 'off');
CREATE INDEX by_day1 ON facts1 USING sift_preagg (ent_id, dt, src_id)
    WITH (base = col1_idx, unnest = 'doc.*',
          measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
          granularity = granule);
ANALYZE ents, mem1, kmap, facts1;

DO $$
DECLARE
    q text := $q$
        WITH scope_e AS MATERIALIZED (
            SELECT e.id FROM ents e
            WHERE e.id IN (SELECT m.ent_id FROM mem1 m WHERE m.g_id = 1)
              AND e.tag = 'A'
        ),
        base_f AS NOT MATERIALIZED (
            SELECT f.id, f.ent_id, f.src_id, f.doc, 'p1'::text AS per
            FROM facts1 f JOIN scope_e e ON e.id = f.ent_id
            WHERE f.dt >= DATE '2026-01-14' AND f.dt <= DATE '2026-01-15'
            UNION ALL
            SELECT f.id, f.ent_id, f.src_id, f.doc, 'p0'::text AS per
            FROM facts1 f JOIN scope_e e ON e.id = f.ent_id
            WHERE f.dt >= DATE '2025-01-14' AND f.dt <= DATE '2025-01-15'
        )
        SELECT bf.per, coalesce(km.cat, r.key) AS cat,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_val,
               count(distinct bf.id) AS n_facts,
               count(distinct bf.ent_id) AS n_ents
        FROM base_f bf
        CROSS JOIN LATERAL jsonb_each(bf.doc) AS r(key, value)
        LEFT JOIN kmap km ON km.src_id = bf.src_id AND km.raw_key = r.key
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
    j_on jsonb;
    sift_node jsonb;
    planned_src text;
    fb text;
    direct_g int;
    resid_g int;
    diffs bigint;
BEGIN
    EXECUTE 'CREATE TEMP TABLE r1_on ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'CREATE TEMP TABLE r1_off ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);
    SELECT count(*) INTO diffs FROM (
        (TABLE r1_on EXCEPT ALL TABLE r1_off)
        UNION ALL
        (TABLE r1_off EXCEPT ALL TABLE r1_on)
    ) d;
    IF diffs <> 0 THEN
        RAISE EXCEPTION 'case1 parity fail: % diffs', diffs;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT, FORMAT JSON) ' || q INTO j_on;
        sift_node := jsonb_path_query_first(j_on, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
        IF sift_node IS NOT NULL THEN
            planned_src := coalesce(sift_node #>> '{Sift,Derived Coverage,Planned Source}', '<none>');
            fb := coalesce(sift_node #>> '{Sift,Derived Coverage,Fallback Reason}', '<none>');
            direct_g := coalesce((sift_node #>> '{Sift,Derived Coverage,Direct Granules}')::int, 0);
            resid_g := coalesce((sift_node #>> '{Sift,Derived Coverage,Residual Granules}')::int, 0);
            IF planned_src = 'by_day1' AND fb = 'cube_cost_exceeds_raw' AND resid_g * 4 >= (direct_g + resid_g) * 3 THEN
                RAISE EXCEPTION 'case1 phantom preagg discount: planned=% direct=% resid=% fb=%',
                    planned_src, direct_g, resid_g, fb;
            END IF;
        END IF;
    END IF;
END $$;

-- Cases 2 & 3: Skewed busy + scattered small entities with high-dim by_day_attrs & by_month_attrs
CREATE UNLOGGED TABLE mem_s (k1 int NOT NULL, ent_id int NOT NULL);
CREATE UNLOGGED TABLE maps_s (c1 int NOT NULL, mkey text NOT NULL, cat text NOT NULL);
CREATE UNLOGGED TABLE facts2 (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    d date NOT NULL,
    c1 int NOT NULL,
    c2 text NOT NULL,
    c3 text NOT NULL,
    c4 text NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO mem_s VALUES (1, 1);
INSERT INTO mem_s SELECT 1, 101 + (i * 75) FROM generate_series(0, 23) i;
INSERT INTO mem_s SELECT 2, e FROM generate_series(1, 2000) e;
CREATE UNIQUE INDEX mem_s_pk ON mem_s (k1, ent_id);

INSERT INTO maps_s SELECT s, 'k' || k, 'cat_' || k FROM generate_series(1, 3) s, generate_series(1, 4) k;
CREATE UNIQUE INDEX maps_s_pk ON maps_s (c1, mkey);

INSERT INTO facts2
SELECT i::bigint,
       1 + ((i - 1) / 8000),
       date '2022-01-01' + (((i - 1) % 8000) * 1460 / 8000),
       1 + (i % 3), 'a' || (i % 2), 'b' || (i % 2), 'c' || (i % 2),
       jsonb_build_object('m', jsonb_build_object(
           'k1', (5 + (i % 6))::float8, 'k2', (4 + ((i + 1) % 7))::float8,
           'k3', (3 + ((i + 2) % 8))::float8, 'k4', (5 + ((i + 3) % 6))::float8
       ))
FROM generate_series(1, 40000) i;

INSERT INTO facts2
SELECT (40000 + i)::bigint,
       101 + ((i - 1) % 1900),
       date '2024-01-01' + ((i * 29) % 730),
       1 + (i % 3), 'a' || (i % 3), 'b' || (i % 2), 'c' || (i % 2),
       jsonb_build_object('m', jsonb_build_object(
           'k1', (5 + (i % 6))::float8, 'k2', (4 + ((i + 1) % 7))::float8,
           'k3', (3 + ((i + 2) % 8))::float8, 'k4', (5 + ((i + 3) % 6))::float8
       ))
FROM generate_series(1, 22800) i;

CREATE INDEX facts2_ent_d_idx ON facts2 (ent_id, d);
CREATE INDEX col2_idx ON facts2 USING sift_col (id, ent_id, d, c1, c2, c3, c4, doc)
    WITH (key_order = 'ent_id, d', paths = 'doc.m.* float8', preagg = 'off');
CREATE INDEX by_month_attrs ON facts2 USING sift_preagg (ent_id, date_trunc('month', d::timestamp), c1, c2, c3, c4)
    WITH (base = col2_idx, unnest = 'doc.m.*',
          measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
          granularity = granule);
CREATE INDEX by_day_attrs ON facts2 USING sift_preagg (ent_id, d, c1, c2, c3, c4)
    WITH (base = col2_idx, unnest = 'doc.m.*',
          measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
          granularity = granule);
ANALYZE mem_s, maps_s, facts2;

DO $$
DECLARE
    c record;
    q text;
    j_on jsonb;
    sift_node jsonb;
    plan_src text;
    act_src text;
    fb text;
    direct_g int;
    resid_g int;
    diffs bigint;
BEGIN
    FOR c IN SELECT * FROM (VALUES
        ('narrow_day', date '2025-11-15', date '2025-12-15'),
        ('multi_month_edge', date '2025-09-15', date '2025-12-15')
    ) AS v(tag, d_lo, d_hi) LOOP
        q := format($q$
            SELECT coalesce(mp.cat, r.key) AS cat,
                   round(avg((r.value #>> '{}')::float8)::numeric, 10) AS avg_val,
                   count(DISTINCT f.id) AS n_rows,
                   count(DISTINCT f.ent_id) AS n_ents,
                   count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS n_hi
            FROM facts2 f
            CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS r(key, value)
            LEFT JOIN maps_s mp ON mp.c1 = f.c1 AND mp.mkey = r.key
            WHERE f.d >= %L::date AND f.d <= %L::date
              AND f.ent_id IN (SELECT ent_id FROM mem_s WHERE k1 = 1)
            GROUP BY 1
            ORDER BY 1
        $q$, c.d_lo, c.d_hi);

        EXECUTE 'CREATE TEMP TABLE r2_on ON COMMIT DROP AS ' || q;
        PERFORM set_config('sift.enable_agg', 'off', true);
        EXECUTE 'CREATE TEMP TABLE r2_off ON COMMIT DROP AS ' || q;
        PERFORM set_config('sift.enable_agg', 'on', true);
        SELECT count(*) INTO diffs FROM (
            (TABLE r2_on EXCEPT ALL TABLE r2_off)
            UNION ALL
            (TABLE r2_off EXCEPT ALL TABLE r2_on)
        ) d;
        DROP TABLE r2_on;
        DROP TABLE r2_off;
        IF diffs <> 0 THEN
            RAISE EXCEPTION 'case % parity fail: % diffs', c.tag, diffs;
        END IF;

        IF current_setting('server_version_num')::int >= 180000 THEN
            EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT, FORMAT JSON) ' || q INTO j_on;
            sift_node := jsonb_path_query_first(j_on, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
            IF sift_node IS NOT NULL THEN
                plan_src := coalesce(sift_node #>> '{Sift,Derived Coverage,Planned Source}', '<none>');
                act_src := coalesce(sift_node #>> '{Sift,Derived Coverage,Actual Source}', '<none>');
                fb := coalesce(sift_node #>> '{Sift,Derived Coverage,Fallback Reason}', '<none>');
                direct_g := coalesce((sift_node #>> '{Sift,Derived Coverage,Direct Granules}')::int, 0);
                resid_g := coalesce((sift_node #>> '{Sift,Derived Coverage,Residual Granules}')::int, 0);
                IF plan_src IN ('by_day_attrs', 'by_month_attrs')
                   AND fb = 'cube_cost_exceeds_raw'
                   AND resid_g > direct_g THEN
                    RAISE EXCEPTION 'case % phantom preagg: plan=% act=% direct=% resid=% fb=%',
                        c.tag, plan_src, act_src, direct_g, resid_g, fb;
                END IF;
            END IF;
        END IF;
    END LOOP;
END $$;

SELECT 'ok' AS short_window_map_cost_check;

RESET search_path;
DROP SCHEMA map_preagg_short_win CASCADE;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET jit;
RESET sift.progress_notices;
RESET sift.async_maintenance;
\if :install_sift
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
