-- Wave 9 Track 1A (T1-2): Remove the two-arm restriction on overlapping groups.
-- Verifies >= 3 overlapping UNION ALL arms with colliding outer keys and duplicate IDs
-- preserve exact multiplicity for additive aggregates and deduplicate COUNT(DISTINCT id).
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE TEMP TABLE t2_facts (
    id         int4 PRIMARY KEY,
    bucket_id  int4 NOT NULL,
    event_date date NOT NULL,
    items      jsonb NOT NULL CHECK (jsonb_typeof(items) = 'array'),
    deleted_at timestamptz
);

INSERT INTO t2_facts
SELECT g,
       (g % 4) + 1,
       DATE '2025-01-01' + (g % 60),
       jsonb_build_array(
           jsonb_build_object(
               'k1', CASE WHEN g % 3 = 0 THEN 'shared' ELSE 'k' || (g % 3) END,
               'k2', CASE WHEN g % 2 = 0 THEN NULL ELSE 's' || (g % 2) END,
               'val', ((g % 8) + 1)::float8
           )
       ),
       NULL
FROM generate_series(1, 2048) g;

CREATE INDEX t2_facts_col ON t2_facts USING sift_col (id, bucket_id, event_date, items, deleted_at)
    WITH (
        key_order = 'bucket_id, event_date',
        paths = 'items[]{k1 astext, k2 astext, val float8}',
        preagg = 'off'
    );

CREATE INDEX t2_facts_preagg ON t2_facts
    USING sift_preagg (bucket_id, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 't2_facts_col',
        unnest      = 'items',
        dims        = 'k1, k2',
        measures    = 'avg(val), count(val), count(distinct id), per_fact',
        granularity = 'granule'
    )
    WHERE deleted_at IS NULL;

VACUUM ANALYZE t2_facts;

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

-- 3 overlapping arms: arm 0 emits 'shared', arm 1 emits k1 (which includes 'shared'),
-- arm 2 emits (k1, k2) where k2 can be NULL (colliding with arm 0 and arm 1) with duplicate IDs.
SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               'shared'::text AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM t2_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 5, 6
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM t2_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3, 5, 6
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, it.k2 AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM t2_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3, 4, 5, 6
    )
    SELECT dt, c1, c2,
           round(avg(v)::numeric, 4) AS avg_v,
           sum(n) AS total_n,
           count(*) AS mult_cnt,
           count(DISTINCT id) AS uniq_ids
    FROM per_fact
    GROUP BY 1, 2, 3
    ORDER BY 1, 2, 3 NULLS FIRST
$$) AS t1_2_overlap_parity;

CREATE TEMP TABLE _t2_plan (j text);
DO $$
DECLARE j jsonb;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    EXPLAIN (ANALYZE, FORMAT JSON)
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               'shared'::text AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM t2_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 5, 6
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM t2_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3, 5, 6
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, it.k2 AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM t2_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3, 4, 5, 6
    )
    SELECT dt, c1, c2, avg(v) AS avg_v, sum(n) AS total_n, count(*) AS mult_cnt, count(DISTINCT id) AS uniq_ids
    FROM per_fact
    GROUP BY 1, 2, 3
    ORDER BY 1, 2, 3 NULLS FIRST INTO j;
    INSERT INTO _t2_plan VALUES (j::text);
END $$;

SELECT (j ~ 'Sift Two-Level Aggregate') AS uses_two_level,
       (j ~ '"Stored Preaggregate Arms": 3') AS three_stored_arms,
       (j ~ 'Pre-Aggregated Granules') AS uses_preagg
FROM _t2_plan;

RESET sift.test_limits;
DROP TABLE _t2_plan;
DROP TABLE t2_facts;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
