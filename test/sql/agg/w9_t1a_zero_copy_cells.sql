-- Wave 9 Track 1A (T1-14): Eliminate repeated full-cell allocation and copying.
-- Verifies zero-copy borrowed cell views, zero per-granule cell heap allocations for
-- normal granules, bounded scratch buffer allocations, and exact PG parity.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE TEMP TABLE t14_facts (
    id         int4 PRIMARY KEY,
    bucket_id  int4 NOT NULL,
    grp_id     int4 NOT NULL,
    event_date date NOT NULL,
    val        int4 NOT NULL,
    items      jsonb NOT NULL CHECK (jsonb_typeof(items) = 'array'),
    deleted_at timestamptz
);

INSERT INTO t14_facts
SELECT g,
       (g % 4) + 1,
       (g % 6) + 1,
       DATE '2025-01-01' + (g % 90),
       (g % 100) + 1,
       jsonb_build_array(jsonb_build_object('k1', 'a' || ((g % 4) + 1), 'val', ((g % 10) + 1)::float8)),
       NULL
FROM generate_series(1, 2048) g;

CREATE INDEX t14_facts_col ON t14_facts USING sift_col (id, bucket_id, grp_id, event_date, val, items, deleted_at)
    WITH (
        key_order = 'bucket_id, event_date',
        paths = 'items[]{k1 astext, val float8}',
        preagg = 'basic'
    );

CREATE INDEX t14_items_preagg ON t14_facts
    USING sift_preagg (bucket_id, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 't14_facts_col',
        unnest      = 'items',
        dims        = 'k1',
        measures    = 'avg(val), count(val), per_fact',
        granularity = 'granule'
    )
    WHERE deleted_at IS NULL;

VACUUM ANALYZE t14_facts;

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

SELECT pg_temp.check_parity($$
    SELECT bucket_id, count(*) AS cnt, sum(val) AS total
    FROM t14_facts
    WHERE deleted_at IS NULL
    GROUP BY 1
    ORDER BY 1
$$) AS flat_parity;

SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, avg(it.val) AS v, count(it.val) AS n
        FROM t14_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4) AND it.val IS NOT NULL
        GROUP BY 1, 2, 3
    )
    SELECT dt, c1, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS cnt
    FROM per_fact GROUP BY 1, 2 ORDER BY 1, 2
$$) AS two_level_parity;

SELECT count(*) > 0 AS stats_reset FROM sift._test_read_stats(true);

DO $$
DECLARE r record;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.parallel_scan = off;
    SET LOCAL enable_seqscan = off;
    FOR r IN
        SELECT bucket_id, count(*) AS cnt, sum(val) AS total
        FROM t14_facts
        WHERE deleted_at IS NULL
        GROUP BY 1
    LOOP NULL; END LOOP;
    FOR r IN
        WITH per_fact AS (
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   it.k1 AS c1, avg(it.val) AS v, count(it.val) AS n
            FROM t14_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4) AND it.val IS NOT NULL
            GROUP BY 1, 2, 3
        )
        SELECT dt, c1, avg(v) AS avg_v, sum(n) AS total_n, count(*) AS cnt
        FROM per_fact GROUP BY 1, 2
    LOOP NULL; END LOOP;
END $$;

SELECT (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_cell_borrows') >= 4 AS used_borrowed_views,
       (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_cell_allocs') = 0 AS zero_cell_allocs,
       (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_fold_scratch_allocs') <= 2 AS bounded_scratch_allocs;

RESET sift.test_limits;
DROP TABLE t14_facts;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
