-- Two-period UNION ALL and VALUES range_dim rolling date windows with
-- coexisting by_month and by_day granule-level map preaggs must:
--   1. Serve interior full-month spans from by_month and boundary partial days
--      from by_day (both on straddling granules and pure-interior granules).
--   2. Preserve exact per-period attribution and COUNT(DISTINCT) with zero
--      double-counting vs PG heap.

\set ON_ERROR_STOP on
SET client_min_messages = warning;
SET sift.progress_notices = off;

DROP SCHEMA IF EXISTS map_preagg_month_day_two_period CASCADE;
CREATE SCHEMA map_preagg_month_day_two_period;
SET search_path = map_preagg_month_day_two_period, public;

CREATE TABLE facts (
    id         bigint PRIMARY KEY,
    ent_id     int NOT NULL,
    src_id     int NOT NULL,
    dt         date NOT NULL,
    deleted_at timestamptz,
    doc        jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (id, ent_id, src_id, dt, deleted_at, doc)
SELECT g,
       1 + ((g - 1) / 12000),
       1 + (g % 2),
       DATE '2025-01-01' + (((g - 1) % 12000) * 730 / 12000)::int,
       NULL,
       jsonb_build_object(
           'k1', round((5.0 + (g % 6))::numeric, 1),
           'k2', round((4.0 + (g % 7))::numeric, 1),
           'k3', round((3.0 + (g % 8))::numeric, 1),
           'k4', round((6.0 + (g % 5))::numeric, 1)
       )
FROM generate_series(1, 48000) AS g;

VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, src_id, dt, deleted_at, doc)
    WITH (key_order = 'ent_id, dt', paths = 'doc.* float8', preagg = basic);

CREATE INDEX by_month ON facts USING sift_preagg (
    ent_id,
    date_trunc('month'::text, dt::timestamp without time zone),
    src_id
)
WITH (
    base = col_idx,
    unnest = 'doc.*',
    measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
)
WHERE deleted_at IS NULL;

CREATE INDEX by_day ON facts USING sift_preagg (
    ent_id,
    dt,
    src_id
)
WITH (
    base = col_idx,
    unnest = 'doc.*',
    measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
)
WHERE deleted_at IS NULL;

ANALYZE facts;

-- Case 1: 2-period UNION ALL rolling 92d window uses by_month+by_day hybrid
-- and matches PG heap exactly.
DO $$
DECLARE
    q text := $q$
        WITH base AS NOT MATERIALIZED (
            SELECT f.id, f.ent_id, f.src_id, f.doc, 'p1'::text AS per
            FROM facts f
            WHERE f.deleted_at IS NULL
              AND f.dt >= DATE '2026-09-15' AND f.dt <= DATE '2026-12-15'
            UNION ALL
            SELECT f.id, f.ent_id, f.src_id, f.doc, 'p2'::text AS per
            FROM facts f
            WHERE f.deleted_at IS NULL
              AND f.dt >= DATE '2025-09-15' AND f.dt <= DATE '2025-12-15'
        )
        SELECT b.per, r.k,
               round(avg((r.v #>> '{}')::float8)::numeric, 6) AS avg_v,
               count(DISTINCT b.id) AS cnt_id
        FROM base b
        CROSS JOIN LATERAL jsonb_each(b.doc) AS r(k, v)
        GROUP BY b.per, r.k
        ORDER BY b.per, r.k
    $q$;
    diffs bigint;
    p jsonb;
    sift_node jsonb;
    act_src text;
    direct_g int;
    resid_g int;
BEGIN
    EXECUTE 'CREATE TEMP TABLE r1_sift ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE r1_pg ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);

    SELECT count(*) INTO diffs FROM (
        (TABLE r1_sift EXCEPT ALL TABLE r1_pg)
        UNION ALL
        (TABLE r1_pg EXCEPT ALL TABLE r1_sift)
    ) d;
    IF diffs <> 0 THEN
        RAISE EXCEPTION 'case 1 (2-period UNION ALL) parity fail: % differing rows', diffs;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT, FORMAT JSON) ' || q INTO p;
        sift_node := jsonb_path_query_first(p, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
        act_src := COALESCE(sift_node #>> '{Sift,Derived Coverage,Actual Source}', 'none');
        direct_g := COALESCE((sift_node #>> '{Sift,Derived Coverage,Direct Granules}')::int, 0);
        resid_g := COALESCE((sift_node #>> '{Sift,Derived Coverage,Residual Granules}')::int, 0);
        IF act_src <> 'by_month' THEN
            RAISE EXCEPTION 'case 1 expected actual source by_month, got % (direct=% resid=%)',
                act_src, direct_g, resid_g;
        END IF;
        IF direct_g <> 15 OR resid_g <> 0 THEN
            RAISE EXCEPTION 'case 1 expected 15 direct / 0 residual granules, got direct=% resid=%',
                direct_g, resid_g;
        END IF;
    END IF;
END $$;

-- Case 2: 2-period VALUES range join with pure-interior + straddling granules
-- (time-ordered table) uses by_month without double-counting interior granules.
CREATE TABLE facts_dt (
    id         bigint PRIMARY KEY,
    ent_id     int NOT NULL,
    dt         date NOT NULL,
    doc        jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_dt (id, ent_id, dt, doc)
SELECT g,
       1 + (g % 20),
       DATE '2025-01-01' + ((g - 1) * 730 / 48000)::int,
       jsonb_build_object(
           'k1', round((5.0 + (g % 6))::numeric, 1),
           'k2', round((4.0 + (g % 7))::numeric, 1)
       )
FROM generate_series(1, 48000) AS g;

VACUUM (FREEZE, ANALYZE) facts_dt;

CREATE INDEX col_dt_idx ON facts_dt USING sift_col (id, ent_id, dt, doc)
    WITH (key_order = 'dt, ent_id', paths = 'doc.* float8', preagg = off);

CREATE INDEX dt_by_month ON facts_dt USING sift_preagg (
    ent_id,
    date_trunc('month'::text, dt::timestamp without time zone)
)
WITH (
    base = col_dt_idx,
    unnest = 'doc.*',
    measures = 'avg(value), count(distinct id)',
    granularity = granule
);

CREATE INDEX dt_by_day ON facts_dt USING sift_preagg (ent_id, dt)
WITH (
    base = col_dt_idx,
    unnest = 'doc.*',
    measures = 'avg(value), count(distinct id)',
    granularity = granule
);

ANALYZE facts_dt;

DO $$
DECLARE
    q text := $q$
        SELECT p.per, r.k,
               round(avg((r.v #>> '{}')::float8)::numeric, 6) AS avg_v,
               count(DISTINCT f.id) AS cnt_id
        FROM facts_dt f
        JOIN (VALUES
            ('p1'::text, DATE '2026-09-15', DATE '2026-12-15'),
            ('p2'::text, DATE '2025-09-15', DATE '2025-12-15')
        ) AS p(per, d_lo, d_hi)
          ON f.dt >= p.d_lo AND f.dt <= p.d_hi
        CROSS JOIN LATERAL jsonb_each(f.doc) AS r(k, v)
        GROUP BY p.per, r.k
        ORDER BY p.per, r.k
    $q$;
    diffs bigint;
    p jsonb;
    sift_node jsonb;
    act_src text;
    direct_g int;
    resid_g int;
BEGIN
    EXECUTE 'CREATE TEMP TABLE r2_sift ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE r2_pg ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);

    SELECT count(*) INTO diffs FROM (
        (TABLE r2_sift EXCEPT ALL TABLE r2_pg)
        UNION ALL
        (TABLE r2_pg EXCEPT ALL TABLE r2_sift)
    ) d;
    IF diffs <> 0 THEN
        RAISE EXCEPTION 'case 2 (VALUES 2-period range_dim) parity fail: % differing rows', diffs;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT, FORMAT JSON) ' || q INTO p;
        sift_node := jsonb_path_query_first(p, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
        act_src := COALESCE(sift_node #>> '{Sift,Derived Coverage,Actual Source}', 'none');
        direct_g := COALESCE((sift_node #>> '{Sift,Derived Coverage,Direct Granules}')::int, 0);
        resid_g := COALESCE((sift_node #>> '{Sift,Derived Coverage,Residual Granules}')::int, 0);
        IF act_src <> 'dt_by_month' THEN
            RAISE EXCEPTION 'case 2 expected actual source dt_by_month, got % (direct=% resid=%)',
                act_src, direct_g, resid_g;
        END IF;
        IF direct_g < 4 OR resid_g <> 0 THEN
            RAISE EXCEPTION 'case 2 expected direct coverage without raw fallback (direct=% resid=%)',
                direct_g, resid_g;
        END IF;
    END IF;
END $$;

SELECT 'ok' AS month_day_two_period_check;

RESET search_path;
DROP SCHEMA map_preagg_month_day_two_period CASCADE;
RESET sift.progress_notices;
RESET client_min_messages;
