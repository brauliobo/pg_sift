-- Wave 2C: Multi-arm Sift Two-Level Aggregate over a granule-level sift_preagg.
-- Verifies that 3 rollup arms (overall / lvl1 / lvl2) over the same sift_preagg
-- achieve 100% parity AND reuse preagg granules cleanly (no missed preagg).
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE facts (
    id         int4 PRIMARY KEY,
    tenant_id  int4 NOT NULL,
    event_date date NOT NULL,
    items      jsonb NOT NULL CHECK (jsonb_typeof(items) = 'array'),
    deleted_at timestamptz
);

INSERT INTO facts
SELECT g,
       (g % 8) + 1,
       DATE '2025-01-01' + ((g % 180)),
       jsonb_build_array(
           jsonb_build_object('lvl1', 'c' || ((g % 6) + 1), 'lvl2', 's' || ((g % 4) + 1), 'tag', CASE WHEN g % 3 = 0 THEN 'pos' ELSE 'neg' END, 'val', ((g % 10) + 1)::float8),
           jsonb_build_object('lvl1', 'c' || (((g + 2) % 6) + 1), 'lvl2', 's' || (((g + 1) % 4) + 1), 'tag', 'pos', 'val', (((g + 3) % 10) + 1)::float8)
       ),
       NULL
FROM generate_series(1, 8192) g;

CREATE INDEX facts_col ON facts USING sift_col (id, tenant_id, event_date, items, deleted_at)
    WITH (
        key_order = 'tenant_id, event_date',
        paths = 'items[]{lvl1 astext, lvl2 astext, tag astext, val float8}',
        preagg = 'basic'
    );

CREATE INDEX facts_items_preagg ON facts
    USING sift_preagg (tenant_id, date_trunc('month', event_date::timestamp))
    WITH (
        base         = 'facts_col',
        unnest       = 'items',
        dims         = 'lvl1, lvl2',
        measures     = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
        element_enum = 'tag',
        granularity  = 'granule'
    )
    WHERE deleted_at IS NULL;

ANALYZE facts;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'CREATE TEMP TABLE _s ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'CREATE TEMP TABLE _p ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO d FROM (
        (SELECT * FROM _s EXCEPT ALL SELECT * FROM _p)
        UNION ALL
        (SELECT * FROM _p EXCEPT ALL SELECT * FROM _s)
    ) x;
    RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.plan_json(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN j::text;
END $$;

-- 3-arm two-level rollup (overall + lvl1 + lvl2) over monthly buckets
SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               'overall'::text AS c, NULL::text AS s, avg(it.val) AS v, count(it.val) AS n
        FROM facts f, LATERAL jsonb_to_recordset(f.items) AS it(lvl1 text, lvl2 text, tag text, val float8)
        WHERE f.deleted_at IS NULL AND f.tenant_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-06-30' AND it.val IS NOT NULL
        GROUP BY 1, 2
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.lvl1 AS c, NULL::text AS s, avg(it.val) AS v, count(it.val) AS n
        FROM facts f, LATERAL jsonb_to_recordset(f.items) AS it(lvl1 text, lvl2 text, tag text, val float8)
        WHERE f.deleted_at IS NULL AND f.tenant_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-06-30' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.lvl1 AS c, it.lvl2 AS s, avg(it.val) AS v, count(it.val) AS n
        FROM facts f, LATERAL jsonb_to_recordset(f.items) AS it(lvl1 text, lvl2 text, tag text, val float8)
        WHERE f.deleted_at IS NULL AND f.tenant_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-06-30' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3, 4
    )
    SELECT dt, c, s, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS fact_cnt
    FROM per_fact
    GROUP BY 1, 2, 3
    ORDER BY 1, 2, 3 NULLS FIRST
$$) AS multi_arm_preagg_parity;

SELECT (p ~ 'Sift Two-Level Aggregate') AS uses_two_level,
       (p ~ 'Pre-Aggregated Granules') AS uses_preagg
FROM (
    SELECT pg_temp.plan_json($$
        WITH per_fact AS (
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   'overall'::text AS c, NULL::text AS s, avg(it.val) AS v, count(it.val) AS n
            FROM facts f, LATERAL jsonb_to_recordset(f.items) AS it(lvl1 text, lvl2 text, tag text, val float8)
            WHERE f.deleted_at IS NULL AND f.tenant_id IN (1, 2, 3, 4)
              AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-06-30' AND it.val IS NOT NULL
            GROUP BY 1, 2
            UNION ALL
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   it.lvl1 AS c, NULL::text AS s, avg(it.val) AS v, count(it.val) AS n
            FROM facts f, LATERAL jsonb_to_recordset(f.items) AS it(lvl1 text, lvl2 text, tag text, val float8)
            WHERE f.deleted_at IS NULL AND f.tenant_id IN (1, 2, 3, 4)
              AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-06-30' AND it.val IS NOT NULL
            GROUP BY 1, 2, 3
            UNION ALL
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   it.lvl1 AS c, it.lvl2 AS s, avg(it.val) AS v, count(it.val) AS n
            FROM facts f, LATERAL jsonb_to_recordset(f.items) AS it(lvl1 text, lvl2 text, tag text, val float8)
            WHERE f.deleted_at IS NULL AND f.tenant_id IN (1, 2, 3, 4)
              AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-06-30' AND it.val IS NOT NULL
            GROUP BY 1, 2, 3, 4
        )
        SELECT dt, c, s, avg(v) AS avg_v, sum(n) AS total_n, count(*) AS fact_cnt
        FROM per_fact
        GROUP BY 1, 2, 3
        ORDER BY 1, 2, 3 NULLS FIRST
    $$) AS p
) q;
