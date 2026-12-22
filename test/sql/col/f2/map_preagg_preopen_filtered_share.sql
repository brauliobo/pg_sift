-- Filtered map preagg reads must apply SIFT_PREAGG_FILTERED_CELL_SHARE in
-- pre-open and plan-time costing and use multi-span dim-0 pruning for sparse
-- scattered entity filters (both lookup join and IN list) instead of falsely
-- rejecting granules as cube_cost_exceeds_raw.

\set ON_ERROR_STOP on
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS install_sift \gset
\if :install_sift
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE SCHEMA map_preagg_preopen_filtered_share;
SET search_path = map_preagg_preopen_filtered_share, public;

-- Case 1: Scattered 5% entity membership lookup over 5x-compressed day+attrs preagg.
CREATE TABLE ents (
    id int4 PRIMARY KEY,
    kind text NOT NULL
);

CREATE TABLE mem1 (
    scope_id int4 NOT NULL,
    ent_id int4 NOT NULL,
    deleted_at timestamptz
);
CREATE INDEX mem1_active_pairs ON mem1 (scope_id, ent_id) WHERE deleted_at IS NULL;

CREATE TABLE dims (
    src_id int4 NOT NULL,
    raw_key text NOT NULL,
    mapped_k1 text,
    mapped_k2 text,
    PRIMARY KEY (src_id, raw_key)
);

CREATE TABLE facts (
    id int8 PRIMARY KEY,
    ent_id int4 NOT NULL,
    src_id int4 NOT NULL,
    fact_date date NOT NULL,
    a1 text NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO ents (id, kind)
SELECT g, 'k' || (g % 4)
FROM generate_series(1, 2000) g;

INSERT INTO mem1 (scope_id, ent_id, deleted_at)
SELECT 1, g, NULL
FROM generate_series(1, 2000) g
WHERE g % 20 = 0;

INSERT INTO dims (src_id, raw_key, mapped_k1, mapped_k2) VALUES
    (1, 'm1', 'c1', NULL),
    (1, 'm2', 'c1', 's1'),
    (1, 'm3', 'c2', NULL),
    (1, 'm4', 'c2', 's2');

INSERT INTO facts (id, ent_id, src_id, fact_date, a1, deleted_at, doc)
SELECT
    g,
    ((g - 1) % 2000) + 1,
    1,
    DATE '2026-11-01' + (((g - 1) / 2000) % 4),
    'a' || (g % 2),
    NULL,
    jsonb_build_object(
        'm', jsonb_build_object(
            'm1', (5 + (g % 6))::float8,
            'm2', (4 + ((g * 3) % 7))::float8,
            'm3', (6 + ((g * 5) % 5))::float8,
            'm4', (3 + ((g * 7) % 8))::float8
        )
    )
FROM generate_series(1, 80000) g; -- fills multiple granules to exercise preopen filtered-share budget

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, src_id, fact_date, a1, deleted_at, doc)
    WITH (key_order = 'ent_id, fact_date', paths = 'doc.m.* float8', preagg = basic);

CREATE INDEX preagg_day_attrs ON facts USING sift_preagg (ent_id, fact_date, src_id, a1)
    WITH (
        base = col_idx,
        unnest = 'doc.m.*',
        measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
        granularity = granule
    )
    WHERE deleted_at IS NULL;

VACUUM (FREEZE, ANALYZE) ents, mem1, dims, facts;

DO $$
DECLARE
    q text := $q$
        WITH sel_ents AS MATERIALIZED (
            SELECT e.id FROM ents e
            WHERE e.id IN (SELECT m.ent_id FROM mem1 m WHERE m.deleted_at IS NULL AND m.scope_id = 1)
        ),
        parsed AS (
            SELECT
                f.id, f.ent_id,
                coalesce(d.mapped_k1, split_part(r.key, '_', 1)) AS k1,
                CASE WHEN d.mapped_k1 IS NOT NULL THEN nullif(d.mapped_k2, '') ELSE nullif(split_part(r.key, '_', 2), '') END AS k2,
                (r.value #>> '{}')::float8 AS val
            FROM facts f
            JOIN sel_ents e ON e.id = f.ent_id
            CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS r(key, value)
            LEFT JOIN dims d ON d.src_id = f.src_id AND d.raw_key = r.key
            WHERE f.deleted_at IS NULL
              AND f.fact_date >= DATE '2026-11-01'
              AND f.fact_date <= DATE '2026-11-04'
        )
        SELECT
            k1, k2,
            round(avg(val)::numeric, 6) AS avg_val,
            count(distinct id) AS facts_c,
            count(distinct ent_id) AS ents_c,
            count(distinct id) FILTER (WHERE val >= 8.0) AS hi_c,
            count(distinct id) FILTER (WHERE val < 6.0) AS lo_c
        FROM parsed
        GROUP BY k1, k2
        ORDER BY k1, k2 NULLS FIRST
    $q$;
    j jsonb;
    agg_node jsonb;
    direct_grans int;
    scanned_grans int;
    answered_stored int;
    diff_cnt bigint;
BEGIN
    EXECUTE 'CREATE TEMP TABLE res_on ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'CREATE TEMP TABLE res_off ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
        UNION ALL
        (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'lookup parity mismatch: % diffs', diff_cnt;
    END IF;

    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO j;
    WITH RECURSIVE walk(n) AS (
        SELECT j->0->'Plan'
        UNION ALL
        SELECT child FROM walk, jsonb_array_elements(COALESCE(walk.n->'Plans', '[]'::jsonb)) child
    )
    SELECT n INTO agg_node
    FROM walk
    WHERE n->>'Custom Plan Provider' = 'Sift Aggregate'
    LIMIT 1;

    direct_grans := COALESCE((agg_node->'Sift'->'Derived Coverage'->>'Direct Granules')::int, 0);
    scanned_grans := COALESCE((agg_node->'Sift'->'Granules'->>'Scanned')::int, 0);
    answered_stored := COALESCE((agg_node->'Sift'->'Granules'->>'Answered From Stored Aggregates')::int, 0);

    IF direct_grans < 1 OR answered_stored <> direct_grans OR scanned_grans <> 0 THEN
        RAISE EXCEPTION 'lookup preagg rejected: direct=%, answered=%, scanned=%',
            direct_grans, answered_stored, scanned_grans;
    END IF;
    RAISE NOTICE 'lookup_ok: diff=0';
END $$;

-- Case 2: Scattered sparse IN list on dim 0 (ent_id) over sorted month preagg.
CREATE TABLE facts_in (
    id bigint NOT NULL,
    ent_id int NOT NULL,
    dt date NOT NULL,
    c1 int NOT NULL,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_in
SELECT
    g,
    1 + (g % 500),
    DATE '2025-01-01' + ((g - 1) / 500),
    (g % 4),
    jsonb_build_object(
        'm', jsonb_build_object(
            'k1', ((g % 10) + 1),
            'k2', (((g + 3) % 10) + 1),
            'k3', (((g + 7) % 10) + 1),
            'k4', (((g + 11) % 10) + 1)
        )
    )
FROM generate_series(1, 60000) g; -- fills multiple granules to exercise IN-filter preopen budget

CREATE INDEX col_in ON facts_in USING sift_col (id, ent_id, dt, c1, doc)
    WITH (key_order = 'dt, ent_id', paths = 'doc.m.* float8', preagg = 'off');

CREATE INDEX by_month ON facts_in USING sift_preagg (ent_id, date_trunc('month', dt::timestamp), c1)
    WITH (
        base = col_in,
        unnest = 'doc.m.*',
        granularity = 'granule',
        refresh = 'manual',
        measures = 'avg(value), count(value), count(distinct id)'
    );

VACUUM (FREEZE, ANALYZE) facts_in;

DO $$
DECLARE
    q text := $q$
        SELECT e.key, count(e.value::float8) AS cnt,
               round(avg(e.value::float8)::numeric, 6) AS avg_v,
               count(DISTINCT id) AS d_id
        FROM facts_in
        CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
        WHERE ent_id IN (1, 100, 200, 300, 400, 500)
          AND dt >= DATE '2025-01-01' AND dt < DATE '2025-05-01'
        GROUP BY e.key
        ORDER BY e.key
    $q$;
    j jsonb;
    agg_node jsonb;
    direct_grans int;
    residual_grans int;
    diff_cnt bigint;
BEGIN
    EXECUTE 'CREATE TEMP TABLE in_on ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE in_off ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM in_on EXCEPT ALL SELECT * FROM in_off)
        UNION ALL
        (SELECT * FROM in_off EXCEPT ALL SELECT * FROM in_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'in_list parity mismatch: % diffs', diff_cnt;
    END IF;

    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO j;
    agg_node := j->0->'Plan';
    direct_grans := COALESCE((agg_node->'Sift'->'Derived Coverage'->>'Direct Granules')::int, 0);
    residual_grans := COALESCE((agg_node->'Sift'->'Derived Coverage'->>'Residual Granules')::int, 0);

    IF direct_grans < 29 OR residual_grans > 1 THEN
        RAISE EXCEPTION 'in_list preagg rejected: direct=%, residual=%',
            direct_grans, residual_grans;
    END IF;
    RAISE NOTICE 'in_list_ok: diff=0';
END $$;

DROP SCHEMA map_preagg_preopen_filtered_share CASCADE;
\if :install_sift
DROP EXTENSION pg_sift;
\endif
