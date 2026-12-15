-- Wave 10 Lane w10-b2 (A14, B6, B7, B19):
-- 1) A14: 1/2/3-arm shared parallel preagg asserting shared payload ownership,
--    shared selection vectors, shared decoded dims, and shared distinct inputs.
-- 2) B6: Zero borrowed-payload cell copies + worker-local group reduction.
-- 3) B7: Single per-cell predicate/selection pass per granule.
-- 4) B19: Proven ordering eliminates redundant final Sort on Sift Two-Level Aggregate,
--    and already-ordered Sift Sort skips sorting.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=256';
SET max_parallel_workers_per_gather = 2;

CREATE TABLE w10_facts (
    id         int4 PRIMARY KEY,
    bucket_id  int4 NOT NULL,
    event_date date NOT NULL,
    items      jsonb NOT NULL CHECK (jsonb_typeof(items) = 'array'),
    deleted_at timestamptz
);

INSERT INTO w10_facts
SELECT g,
       (g % 4) + 1,
       DATE '2025-01-01' + (g % 90),
       jsonb_build_array(
           jsonb_build_object(
               'k1', 'a' || ((g % 4) + 1),
               'k2', 'b' || ((g % 3) + 1),
               'tag', 't' || ((g % 5) + 1),
               'val', ((g % 10) + 1)::float8
           )
       ),
       NULL
FROM generate_series(1, 2048) g;

VACUUM (FREEZE, ANALYZE) w10_facts;

CREATE INDEX w10_facts_col ON w10_facts USING sift_col (id, bucket_id, event_date, items, deleted_at)
    WITH (
        key_order = 'bucket_id, event_date',
        paths = 'items[]{k1 astext, k2 astext, tag astext, val float8}',
        preagg = 'off'
    );

CREATE INDEX w10_facts_preagg ON w10_facts
    USING sift_preagg (bucket_id, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 'w10_facts_col',
        unnest      = 'items',
        dims        = 'k1, k2',
        measures    = 'avg(val), count(val), count(distinct id), per_fact',
        granularity = 'granule'
    )
    WHERE deleted_at IS NULL;

VACUUM ANALYZE w10_facts;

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

-- Parity checks for 1-arm, 2-arm, 3-arm rollups and DESC/NULLS FIRST ordering
SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, it.k2 AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM w10_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3, 4, 5, 6
    )
    SELECT dt, c1, c2, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS cnt
    FROM per_fact
    GROUP BY 1, 2, 3
    ORDER BY 1 DESC, 2, 3 NULLS FIRST
$$) AS parity_1arm;

SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               'all'::text AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM w10_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 5, 6
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM w10_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3, 5, 6
    )
    SELECT dt, c1, c2, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS cnt
    FROM per_fact
    GROUP BY 1, 2, 3
    ORDER BY 1, 2, 3 NULLS FIRST
$$) AS parity_2arm;

SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               'all'::text AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM w10_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 5, 6
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM w10_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3, 5, 6
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, it.k2 AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM w10_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3, 4, 5, 6
    )
    SELECT dt, c1, c2, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS cnt
    FROM per_fact
    GROUP BY 1, 2, 3
    ORDER BY 1, 2, 3 NULLS FIRST
$$) AS parity_3arm;

-- Compare 1, 2, 3 arms: verify shared payload, shared selection, shared dims, zero copies, worker reduction, and no final Sort
CREATE TEMP TABLE _w10_stats (
    arms int,
    uses_two bool,
    no_top_sort bool,
    traversals bigint,
    gran_reads bigint,
    payload_hits bigint,
    pass_hits bigint,
    dim_hits bigint,
    cell_allocs bigint,
    pass_evals bigint,
    reduced_cells bigint,
    reduced_groups bigint
);

DO $$
DECLARE
    j jsonb;
    q1 text := $q$
        WITH per_fact AS (
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   it.k1 AS c1, it.k2 AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
            FROM w10_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
              AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
            GROUP BY 1, 2, 3, 4, 5, 6
        )
        SELECT dt, c1, c2, avg(v) AS avg_v, sum(n) AS total_n, count(*) AS cnt
        FROM per_fact GROUP BY 1, 2, 3 ORDER BY 1, 2, 3 NULLS FIRST
    $q$;
    q2 text := $q$
        WITH per_fact AS (
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   'all'::text AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
            FROM w10_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
              AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
            GROUP BY 1, 2, 5, 6
            UNION ALL
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   it.k1 AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
            FROM w10_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
              AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
            GROUP BY 1, 2, 3, 5, 6
        )
        SELECT dt, c1, c2, avg(v) AS avg_v, sum(n) AS total_n, count(*) AS cnt
        FROM per_fact GROUP BY 1, 2, 3 ORDER BY 1, 2, 3 NULLS FIRST
    $q$;
    q3 text := $q$
        WITH per_fact AS (
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   'all'::text AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
            FROM w10_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
              AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
            GROUP BY 1, 2, 5, 6
            UNION ALL
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   it.k1 AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
            FROM w10_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
              AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
            GROUP BY 1, 2, 3, 5, 6
            UNION ALL
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   it.k1 AS c1, it.k2 AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
            FROM w10_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
              AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
            GROUP BY 1, 2, 3, 4, 5, 6
        )
        SELECT dt, c1, c2, avg(v) AS avg_v, sum(n) AS total_n, count(*) AS cnt
        FROM per_fact GROUP BY 1, 2, 3 ORDER BY 1, 2, 3 NULLS FIRST
    $q$;
    qs text[] := ARRAY[q1, q2, q3];
    k int;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    FOR k IN 1..3 LOOP
        PERFORM sift._test_read_stats(true);
        EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || qs[k] INTO j;
        INSERT INTO _w10_stats
        SELECT k,
               (j::text ~ 'Sift Two-Level Aggregate'),
               (j->0->'Plan'->>'Node Type') <> 'Sort',
               (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_source_traversals'),
               (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_gran_reads'),
               (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_payload_cache_hits'),
               (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_shared_pass_hits'),
               (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_shared_dim_hits'),
               (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_cell_allocs'),
               (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_cell_pass_evals'),
               (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_worker_reduced_cells'),
               (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_worker_reduced_groups');
    END LOOP;
END $$;

SELECT arms,
       uses_two,
       no_top_sort,
       traversals = 1 AS one_traversal,
       gran_reads = (SELECT gran_reads FROM _w10_stats WHERE arms = 1) AS same_gran_reads,
       pass_evals = (SELECT pass_evals FROM _w10_stats WHERE arms = 1) AS same_pass_evals,
       cell_allocs = 0 AS zero_cell_copies,
       (arms = 1 AND payload_hits = 0) OR (arms > 1 AND payload_hits = (arms - 1) * gran_reads) AS payload_hits_ok,
       (arms = 1 AND pass_hits = 0) OR (arms > 1 AND pass_hits = (arms - 1) * gran_reads) AS pass_hits_ok,
       (arms = 1 AND dim_hits = 0) OR (arms > 1 AND dim_hits >= (arms - 1) * gran_reads) AS dim_hits_ok,
       ((arms = 1 AND reduced_cells >= reduced_groups AND reduced_groups > 0) OR
        (arms > 1 AND reduced_cells > reduced_groups AND reduced_groups > 0)) AS worker_reduced_ok
FROM _w10_stats
ORDER BY arms;

-- Shared distinct inputs across 2 overlapping arms (A14)
SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               'a1'::text AS c1, it.k1 AS g1, it.k2 AS g2
        FROM w10_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 4, 5
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, it.k1 AS g1, it.k2 AS g2
        FROM w10_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3, 4, 5
    )
    SELECT dt, c1, count(DISTINCT id) AS ndist
    FROM per_fact
    GROUP BY 1, 2
    ORDER BY 1, 2
$$) AS parity_shared_dist;

SELECT count(*) > 0 AS reset_ok FROM sift._test_read_stats(true);
SET enable_seqscan = off;
WITH per_fact AS (
    SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
           'a1'::text AS c1, it.k1 AS g1, it.k2 AS g2
    FROM w10_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
    WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
      AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
    GROUP BY 1, 2, 4, 5
    UNION ALL
    SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
           it.k1 AS c1, it.k1 AS g1, it.k2 AS g2
    FROM w10_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
    WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
      AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
    GROUP BY 1, 2, 3, 4, 5
)
SELECT count(*) AS nrows, sum(ndist) AS sum_ndist FROM (
    SELECT dt, c1, count(DISTINCT id) AS ndist FROM per_fact GROUP BY 1, 2 ORDER BY 1, 2
) q;
RESET enable_seqscan;
SELECT (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_shared_dist_hits') > 0 AS shared_dist_hits_ok;

-- B19: Sift Sort skips sorting when input rows are already ordered
SELECT count(*) > 0 AS reset_ok FROM sift._test_read_stats(true);
SET enable_seqscan = off;
SET max_parallel_workers_per_gather = 0;
SELECT count(*) AS sorted_rows FROM (
    SELECT d1, d2 FROM (
        SELECT 'k' || lpad((id / 32)::text, 3, '0') AS d1, id AS d2
        FROM w10_facts
        ORDER BY id
        OFFSET 0
    ) s
    WHERE EXISTS (SELECT 1 FROM (SELECT bucket_id, count(*) FROM w10_facts GROUP BY bucket_id) e)
    ORDER BY d1, d2
) q;
RESET max_parallel_workers_per_gather;
RESET enable_seqscan;
SELECT (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_rank_sort_skips') >= 1 AS rank_sort_skipped;

RESET max_parallel_workers_per_gather;
RESET sift.test_limits;
DROP TABLE _w10_stats;
DROP TABLE w10_facts;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
