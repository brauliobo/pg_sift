-- Wave 9 Track 1A (T1-20): Improve lookup predicate and binding reuse across granules/arms.
-- Verifies stored preagg bindings are opened once and reused across compatible arms,
-- and exact bidirectional EXCEPT ALL parity vs sift.enable_agg = off.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE TEMP TABLE t20_facts (
    id         int4 PRIMARY KEY,
    bucket_id  int4 NOT NULL,
    event_date date NOT NULL,
    items      jsonb NOT NULL CHECK (jsonb_typeof(items) = 'array'),
    deleted_at timestamptz
);

INSERT INTO t20_facts
SELECT g,
       (g % 4) + 1,
       DATE '2025-01-01' + (g % 90),
       jsonb_build_array(
           jsonb_build_object('k1', 'a' || ((g % 4) + 1), 'k2', 'b' || ((g % 3) + 1), 'val', ((g % 10) + 1)::float8)
       ),
       NULL
FROM generate_series(1, 2048) g;

CREATE INDEX t20_facts_col ON t20_facts USING sift_col (id, bucket_id, event_date, items, deleted_at)
    WITH (
        key_order = 'bucket_id, event_date',
        paths = 'items[]{k1 astext, k2 astext, val float8}',
        preagg = 'off'
    );

CREATE INDEX t20_facts_preagg ON t20_facts
    USING sift_preagg (bucket_id, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 't20_facts_col',
        unnest      = 'items',
        dims        = 'k1, k2',
        measures    = 'avg(val), count(val), per_fact',
        granularity = 'granule'
    )
    WHERE deleted_at IS NULL;

VACUUM ANALYZE t20_facts;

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
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               'all'::text AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM t20_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 5, 6
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM t20_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3, 5, 6
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, it.k2 AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
        FROM t20_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3, 4, 5, 6
    )
    SELECT dt, c1, c2, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS cnt
    FROM per_fact GROUP BY 1, 2, 3 ORDER BY 1, 2, 3 NULLS FIRST
$$) AS t1_20_parity;

SELECT count(*) > 0 AS stats_reset FROM sift._test_read_stats(true);

DO $$
DECLARE r record;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    FOR r IN
        WITH per_fact AS (
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   'all'::text AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
            FROM t20_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
              AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
            GROUP BY 1, 2, 5, 6
            UNION ALL
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   it.k1 AS c1, NULL::text AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
            FROM t20_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
              AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
            GROUP BY 1, 2, 3, 5, 6
            UNION ALL
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   it.k1 AS c1, it.k2 AS c2, it.k1 AS g1, it.k2 AS g2, avg(it.val) AS v, count(it.val) AS n
            FROM t20_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
              AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
            GROUP BY 1, 2, 3, 4, 5, 6
        )
        SELECT dt, c1, c2, avg(v) AS avg_v, sum(n) AS total_n, count(*) AS cnt
        FROM per_fact GROUP BY 1, 2, 3
    LOOP NULL; END LOOP;
END $$;

SELECT (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_stored_opens') = 1 AS single_stored_open,
       (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_stored_reuses') = 2 AS two_arm_reuses;

RESET sift.test_limits;
DROP TABLE t20_facts;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
