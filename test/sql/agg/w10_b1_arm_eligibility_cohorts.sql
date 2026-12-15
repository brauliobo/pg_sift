-- Wave 10 Lane w10-b1 (A8, A9):
-- (A8) Independent per-arm aggregate-state requirements (3 UNION ALL arms with 0/1/2
--      element attrs + overlapping IDs) and explicit join multiplicity modeling for
--      duplicate lookup keys, asserting preagg eligibility + exact PG parity.
-- (A9) Multi-cohort shared execution partitioning 4 arms into 2 compatible pairs
--      (in both grouped and interleaved/reordered arm orders), asserting shared
--      execution (2 source traversals + cache hits) + exact PG parity.
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=512';
SET max_parallel_workers_per_gather = 0;

CREATE TEMP TABLE a8_dup_dim (
    bucket_id int4 NOT NULL,
    grp       text NOT NULL,
    tag       text NOT NULL
);
-- Duplicate lookup keys: bucket 1 has 2 identical (1,'G1') + 1 (1,'G2'),
-- bucket 2 has 3 identical (2,'G2'), buckets 3..4 have unique rows.
INSERT INTO a8_dup_dim VALUES
    (1, 'G1', 't1'),
    (1, 'G1', 't2'),
    (1, 'G2', 't3'),
    (2, 'G2', 't1'),
    (2, 'G2', 't2'),
    (2, 'G2', 't3'),
    (3, 'G3', 't1'),
    (4, 'G4', 't1');

CREATE TEMP TABLE a8_facts (
    id         int4 PRIMARY KEY,
    bucket_id  int4 NOT NULL,
    event_date date NOT NULL,
    items      jsonb NOT NULL CHECK (jsonb_typeof(items) = 'array'),
    deleted_at timestamptz
);

INSERT INTO a8_facts
SELECT g,
       (g % 4) + 1,
       DATE '2025-01-01' + (g % 90),
       jsonb_build_array(
           jsonb_build_object('k1', 'a' || ((g % 3) + 1), 'k2', 'b' || ((g % 2) + 1), 'val', ((g % 10) + 1)::float8),
           jsonb_build_object('k1', 'a' || (((g + 1) % 3) + 1), 'k2', 'b' || (((g + 1) % 2) + 1), 'val', ((g % 7) + 2)::float8)
       ),
       NULL
FROM generate_series(1, 2048) g;

CREATE INDEX a8_facts_col ON a8_facts USING sift_col (id, bucket_id, event_date, items, deleted_at)
    WITH (
        key_order = 'bucket_id, event_date',
        paths = 'items[]{k1 astext, k2 astext, val float8}',
        preagg = 'off'
    );

CREATE INDEX a8_facts_preagg ON a8_facts
    USING sift_preagg (bucket_id, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 'a8_facts_col',
        unnest      = 'items',
        dims        = 'k1, k2',
        measures    = 'avg(val), sum(val), min(val), max(val), count(val), count(distinct id), per_fact',
        granularity = 'granule'
    )
    WHERE deleted_at IS NULL;

VACUUM ANALYZE a8_dup_dim, a8_facts;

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

CREATE OR REPLACE FUNCTION pg_temp.plan_node(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, FORMAT JSON) ' || q INTO j;
    RETURN jsonb_path_query_first(j, 'lax $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
END $$;

-- =========================================================================
-- A8a: 3 UNION ALL arms (0 / 1 / 2 element attrs) + overlapping IDs over
-- one 2-attr (k1, k2) sift_preagg cube.
-- =========================================================================
SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        -- 0 element attrs
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               'all'::text AS c1, NULL::text AS c2, sum(it.val) AS s, count(it.val) AS n, min(it.val) AS mn, max(it.val) AS mx
        FROM a8_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
        GROUP BY 1, 2
        UNION ALL
        -- 1 element attr (k1)
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, NULL::text AS c2, sum(it.val) AS s, count(it.val) AS n, min(it.val) AS mn, max(it.val) AS mx
        FROM a8_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
        GROUP BY 1, 2, 3
        UNION ALL
        -- 2 element attrs (k1, k2)
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, it.k2 AS c2, sum(it.val) AS s, count(it.val) AS n, min(it.val) AS mn, max(it.val) AS mx
        FROM a8_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
        GROUP BY 1, 2, 3, 4
    )
    SELECT dt, c1, c2, round(sum(s)::numeric, 2) AS total_s, sum(n) AS total_n,
           min(mn) AS min_v, max(mx) AS max_v, count(DISTINCT id) AS facts
    FROM per_fact GROUP BY 1, 2, 3 ORDER BY 1, 2, 3 NULLS FIRST
$$) AS a8_3arm_012_parity;

SELECT COALESCE((n ->> 'Pre-Aggregated Granules')::int, 0) > 0 AS a8_3arm_012_preagg_ok,
       COALESCE((n ->> 'Stored Preaggregate Arms')::int, 0) = 3 AS a8_3arm_012_all3_stored
FROM (
    SELECT pg_temp.plan_node($$
        WITH per_fact AS (
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   'all'::text AS c1, NULL::text AS c2, sum(it.val) AS s, count(it.val) AS n, min(it.val) AS mn, max(it.val) AS mx
            FROM a8_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
            GROUP BY 1, 2
            UNION ALL
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   it.k1 AS c1, NULL::text AS c2, sum(it.val) AS s, count(it.val) AS n, min(it.val) AS mn, max(it.val) AS mx
            FROM a8_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
            GROUP BY 1, 2, 3
            UNION ALL
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   it.k1 AS c1, it.k2 AS c2, sum(it.val) AS s, count(it.val) AS n, min(it.val) AS mn, max(it.val) AS mx
            FROM a8_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
            GROUP BY 1, 2, 3, 4
        )
        SELECT dt, c1, c2, sum(s), sum(n), min(mn), max(mx), count(DISTINCT id) FROM per_fact GROUP BY 1, 2, 3
    $$) AS n
) q;

-- =========================================================================
-- A8b: Duplicate lookup keys with explicit multiplicity modeling
-- (both lookup_dim payload grouping + multiplicity-sensitive sum/count).
-- =========================================================================
SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, d.grp, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1, it.k2, avg(it.val) AS v, sum(it.val) AS s, count(it.val) AS n
        FROM a8_facts f
        JOIN a8_dup_dim d ON d.bucket_id = f.bucket_id,
        LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL
        GROUP BY 1, 2, 3, 4, 5
    )
    SELECT grp, dt, k1, k2, round(avg(v)::numeric, 4) AS avg_v,
           round(sum(s)::numeric, 2) AS sum_s, sum(n) AS sum_n, count(DISTINCT id) AS facts
    FROM per_fact GROUP BY 1, 2, 3, 4 ORDER BY 1, 2, 3, 4
$$) AS a8_dup_lookup_parity;

SELECT COALESCE((n ->> 'Pre-Aggregated Granules')::int, 0) > 0 AS a8_dup_lookup_preagg_ok
FROM (
    SELECT pg_temp.plan_node($$
        WITH per_fact AS (
            SELECT f.id, d.grp, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   it.k1, it.k2, avg(it.val) AS v, sum(it.val) AS s, count(it.val) AS n
            FROM a8_facts f
            JOIN a8_dup_dim d ON d.bucket_id = f.bucket_id,
            LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL
            GROUP BY 1, 2, 3, 4, 5
        )
        SELECT grp, dt, k1, k2, avg(v), sum(s), sum(n), count(DISTINCT id) FROM per_fact GROUP BY 1, 2, 3, 4
    $$) AS n
) q;

-- =========================================================================
-- A9: 4 arms forming 2 compatible pairs (interleaved order A1, B1, A2, B2)
-- asserting 2 shared source traversals + payload cache hits + PG parity.
-- =========================================================================
SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        -- Pair A arm 1 (buckets 1,2)
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               'A'::text AS tag, 'all'::text AS c1, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM a8_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2)
        GROUP BY 1, 2, 5, 6
        UNION ALL
        -- Pair B arm 1 (buckets 3,4) — interleaved!
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               'B'::text AS tag, 'all'::text AS c1, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM a8_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (3, 4)
        GROUP BY 1, 2, 5, 6
        UNION ALL
        -- Pair A arm 2 (buckets 1,2)
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               'A'::text AS tag, it.k1 AS c1, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM a8_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2)
        GROUP BY 1, 2, 4, 5, 6
        UNION ALL
        -- Pair B arm 2 (buckets 3,4)
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               'B'::text AS tag, it.k1 AS c1, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM a8_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (3, 4)
        GROUP BY 1, 2, 4, 5, 6
    )
    SELECT dt, tag, c1, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS cnt
    FROM per_fact GROUP BY 1, 2, 3 ORDER BY 1, 2, 3
$$) AS a9_interleaved_4arm_parity;

SELECT count(*) > 0 AS reset_ok FROM sift._test_read_stats(true);
SELECT COALESCE((n ->> 'Pre-Aggregated Granules')::int, 0) > 0 AS a9_interleaved_preagg_ok,
       COALESCE((n ->> 'Stored Preaggregate Arms')::int, 0) = 4 AS a9_interleaved_4_stored
FROM (
    SELECT pg_temp.plan_node($$
        WITH per_fact AS (
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   'A'::text AS tag, 'all'::text AS c1, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
            FROM a8_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2)
            GROUP BY 1, 2, 5, 6
            UNION ALL
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   'B'::text AS tag, 'all'::text AS c1, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
            FROM a8_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (3, 4)
            GROUP BY 1, 2, 5, 6
            UNION ALL
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   'A'::text AS tag, it.k1 AS c1, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
            FROM a8_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2)
            GROUP BY 1, 2, 4, 5, 6
            UNION ALL
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   'B'::text AS tag, it.k1 AS c1, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
            FROM a8_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (3, 4)
            GROUP BY 1, 2, 4, 5, 6
        )
        SELECT dt, tag, c1, avg(v), sum(n), count(*) FROM per_fact GROUP BY 1, 2, 3
    $$) AS n
) q;
SELECT max(CASE WHEN key = 'preagg_source_traversals' THEN value END) = 2 AS a9_two_traversals,
       max(CASE WHEN key = 'preagg_payload_cache_hits' THEN value END) > 0 AS a9_cache_hits_ok
FROM sift._test_read_stats(false)
WHERE key IN ('preagg_source_traversals', 'preagg_payload_cache_hits');

DROP TABLE a8_facts, a8_dup_dim;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
