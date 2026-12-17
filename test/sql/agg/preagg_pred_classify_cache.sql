-- Wave 10 Lane A2 (A7, A10, A11):
-- A7: Unified predicate classification (implied / cell-evaluable / zone-decidable / unresolved)
--     across =, IN, IS NULL, prepared params, aligned ranges, daily equality, partial-month bounds.
-- A10: Separate permanent definition incompatibility from per-part layout/optional-attr availability.
-- A11: Per-candidate freshness (irrelevant col mutation, wider-index col mutation, row delete without reindex).
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=256';
SET max_parallel_workers_per_gather = 0;

CREATE SCHEMA w10_a2_pc;
SET search_path = w10_a2_pc, public;

CREATE TABLE pc_facts (
    id         int4 PRIMARY KEY,
    part_k     int4 NOT NULL,
    event_date date NOT NULL,
    extra_col  int4 NOT NULL,
    note       text NOT NULL,
    deleted_at timestamptz,
    metrics    jsonb NOT NULL
);

INSERT INTO pc_facts
SELECT g,
       (g % 4) + 1,
       DATE '2025-01-01' + ((g - 1) / 16),
       (g % 10) + 1,
       'n' || (g % 5),
       CASE WHEN g % 25 = 0 THEN TIMESTAMPTZ '2025-06-01 00:00:00+00' ELSE NULL END,
       jsonb_build_object('c1', ((g % 5) + 1)::float8, 'c2', (((g + 1) % 5) + 1)::float8)
FROM generate_series(1, 2048) g;

CREATE INDEX pc_facts_col ON pc_facts
    USING sift_col (id, part_k, event_date, extra_col, note, deleted_at, metrics)
    WITH (
        key_order = 'event_date, part_k',
        paths = 'metrics.* float8',
        preagg = 'off'
    );

CREATE INDEX pc_narrow_pa ON pc_facts
    USING sift_preagg (part_k, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 'pc_facts_col',
        unnest      = 'metrics.*',
        measures    = 'avg(value), count(value)',
        granularity = 'granule'
    )
    WHERE deleted_at IS NULL;

CREATE INDEX pc_wider_pa ON pc_facts
    USING sift_preagg (part_k, extra_col, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 'pc_facts_col',
        unnest      = 'metrics.*',
        measures    = 'avg(value), count(value)',
        granularity = 'part'
    )
    WHERE deleted_at IS NULL;

CREATE INDEX pc_narrow_part_pa ON pc_facts
    USING sift_preagg (part_k, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 'pc_facts_col',
        unnest      = 'metrics.*',
        measures    = 'avg(value), count(value)',
        granularity = 'part'
    )
    WHERE deleted_at IS NULL;

VACUUM (FREEZE, ANALYZE) pc_facts;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'CREATE TEMP TABLE _s ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'SET LOCAL enable_seqscan = on';
    EXECUTE 'CREATE TEMP TABLE _p ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO d FROM (
        (SELECT * FROM _s EXCEPT ALL SELECT * FROM _p)
        UNION ALL
        (SELECT * FROM _p EXCEPT ALL SELECT * FROM _s)
    ) x;
    DROP TABLE _s, _p;
    RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.preagg_grans(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN coalesce((jsonb_path_query_first(j, '$.**."Answered From Stored Aggregates"') #>> '{}')::bigint,
                    (jsonb_path_query_first(j, '$.**."Pre-Aggregated Granules"') #>> '{}')::bigint,
                    0);
END $$;

-- A7: Table-driven predicate matrix (=, IN, IS NULL, aligned range, daily eq, partial-month bounds)
SELECT tag,
       pg_temp.check_parity(sql_text) AS parity,
       pg_temp.preagg_grans(sql_text) > 0 AS preagg_hit
FROM (VALUES
    ('a7_eq',
     $$SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
       FROM w10_a2_pc.pc_facts f
       CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
       WHERE f.deleted_at IS NULL AND f.part_k = 2
       GROUP BY kv.key ORDER BY kv.key$$),
    ('a7_in',
     $$SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
       FROM w10_a2_pc.pc_facts f
       CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
       WHERE f.deleted_at IS NULL AND f.part_k IN (1, 3)
       GROUP BY kv.key ORDER BY kv.key$$),
    ('a7_is_null',
     $$SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
       FROM w10_a2_pc.pc_facts f
       CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
       WHERE f.deleted_at IS NULL
       GROUP BY kv.key ORDER BY kv.key$$),
    ('a7_aligned_range',
     $$SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
       FROM w10_a2_pc.pc_facts f
       CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
       WHERE f.deleted_at IS NULL
         AND f.event_date >= DATE '2025-02-01' AND f.event_date < DATE '2025-04-01'
       GROUP BY kv.key ORDER BY kv.key$$),
    ('a7_daily_eq',
     $$SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
       FROM w10_a2_pc.pc_facts f
       CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
       WHERE f.deleted_at IS NULL AND f.event_date = DATE '2025-02-15'
       GROUP BY kv.key ORDER BY kv.key$$),
    ('a7_partial_month',
     $$SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
       FROM w10_a2_pc.pc_facts f
       CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
       WHERE f.deleted_at IS NULL
         AND f.event_date >= DATE '2025-01-15' AND f.event_date < DATE '2025-04-10'
       GROUP BY kv.key ORDER BY kv.key$$)
) AS cases(tag, sql_text);

-- A7: Prepared parameters (= $1, date range $2..$3)
SET plan_cache_mode = force_generic_plan;
PREPARE a7_prep(int4, date, date) AS
    SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
    FROM w10_a2_pc.pc_facts f
    CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
    WHERE f.deleted_at IS NULL AND f.part_k = $1
      AND f.event_date >= $2 AND f.event_date < $3
    GROUP BY kv.key ORDER BY kv.key;

SET sift.enable_agg = on;
SET enable_seqscan = off;
EXECUTE a7_prep(2, DATE '2025-02-01', DATE '2025-04-01');
SET sift.enable_agg = off;
SET enable_seqscan = on;
EXECUTE a7_prep(2, DATE '2025-02-01', DATE '2025-04-01');
RESET sift.enable_agg;
RESET enable_seqscan;
RESET plan_cache_mode;
DEALLOCATE a7_prep;

-- A11: Mutate irrelevant col, wider-index col, and delete a row without reindex
UPDATE pc_facts SET note = 'updated' WHERE id IN (10, 500, 1000, 1500);

SELECT 'a11_irrelevant_col',
       pg_temp.check_parity($$
           SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
           FROM w10_a2_pc.pc_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           WHERE f.deleted_at IS NULL AND f.part_k = 1
           GROUP BY kv.key ORDER BY kv.key
       $$) AS parity,
       pg_temp.preagg_grans($$
           SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
           FROM w10_a2_pc.pc_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           WHERE f.deleted_at IS NULL AND f.part_k = 1
           GROUP BY kv.key ORDER BY kv.key
       $$) > 0 AS preagg_hit;

UPDATE pc_facts SET extra_col = extra_col + 1 WHERE id IN (20, 600, 1200);

SELECT 'a11_wider_col',
       pg_temp.check_parity($$
           SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
           FROM w10_a2_pc.pc_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           WHERE f.deleted_at IS NULL AND f.part_k = 1
           GROUP BY kv.key ORDER BY kv.key
       $$) AS parity,
       pg_temp.preagg_grans($$
           SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
           FROM w10_a2_pc.pc_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           WHERE f.deleted_at IS NULL AND f.part_k = 1
           GROUP BY kv.key ORDER BY kv.key
       $$) > 0 AS preagg_hit;

DELETE FROM pc_facts WHERE id = 42;

SELECT 'a11_delete_no_reindex',
       pg_temp.check_parity($$
           SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
           FROM w10_a2_pc.pc_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           WHERE f.deleted_at IS NULL AND f.part_k = 2
           GROUP BY kv.key ORDER BY kv.key
       $$) AS parity,
       pg_temp.preagg_grans($$
           SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
           FROM w10_a2_pc.pc_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           WHERE f.deleted_at IS NULL AND f.part_k = 2
           GROUP BY kv.key ORDER BY kv.key
       $$) > 0 AS preagg_hit;

-- A10: Successive parts differing in optional attribute availability
CREATE TABLE opt_parts (
    id      int4 PRIMARY KEY,
    part_k  int4 NOT NULL,
    metrics jsonb NOT NULL
);

INSERT INTO opt_parts
SELECT g, 1,
       jsonb_build_object('c1', ((g % 4) + 1)::float8)
FROM generate_series(1, 512) g;

CREATE INDEX opt_parts_col ON opt_parts
    USING sift_col (id, part_k, metrics)
    WITH (
        key_order = 'part_k, id',
        paths = 'metrics.* float8',
        preagg = 'off'
    );

CREATE INDEX opt_parts_pa ON opt_parts
    USING sift_preagg (part_k)
    WITH (
        base        = 'opt_parts_col',
        unnest      = 'metrics.*',
        measures    = 'avg(value), count(value)',
        granularity = 'granule'
    );

INSERT INTO opt_parts
SELECT g, 2,
       jsonb_build_object('c1', ((g % 4) + 1)::float8, 'c2', (((g + 1) % 4) + 1)::float8)
FROM generate_series(513, 1024) g;

VACUUM (FREEZE, ANALYZE) opt_parts;

SELECT 'a10_successive_parts',
       pg_temp.check_parity($$
           SELECT f.part_k, kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
           FROM w10_a2_pc.opt_parts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY f.part_k, kv.key
           ORDER BY f.part_k, kv.key
       $$) AS parity,
       pg_temp.preagg_grans($$
           SELECT f.part_k, kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
           FROM w10_a2_pc.opt_parts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY f.part_k, kv.key
           ORDER BY f.part_k, kv.key
       $$) > 0 AS preagg_hit;

DROP SCHEMA w10_a2_pc CASCADE;
DROP EXTENSION pg_sift_test, pg_sift;
