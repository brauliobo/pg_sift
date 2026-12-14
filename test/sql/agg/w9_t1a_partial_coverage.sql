-- Wave 9 Track 1A (T1-3): Avoid abandoning stored execution after the first uncovered granule.
-- Invalidating the FIRST granule vs invalidating the LAST granule must yield equal stored
-- coverage and exact bidirectional EXCEPT ALL parity vs sift.enable_agg = off.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE TEMP TABLE t3_first (
    id         int4 PRIMARY KEY,
    bucket_id  int4 NOT NULL,
    event_date date NOT NULL,
    items      jsonb NOT NULL CHECK (jsonb_typeof(items) = 'array'),
    deleted_at timestamptz
);

CREATE TEMP TABLE t3_last (LIKE t3_first INCLUDING ALL);

INSERT INTO t3_first
SELECT g,
       ((g - 1) / 512) + 1,
       DATE '2025-01-01' + (g % 60),
       jsonb_build_array(jsonb_build_object('k1', 'a' || ((g % 4) + 1), 'val', ((g % 10) + 1)::float8)),
       NULL
FROM generate_series(1, 2048) g;

INSERT INTO t3_last SELECT * FROM t3_first;

CREATE INDEX t3_first_col ON t3_first USING sift_col (id, bucket_id, event_date, items, deleted_at)
    WITH (key_order = 'bucket_id, event_date', paths = 'items[]{k1 astext, val float8}', preagg = 'off');
CREATE INDEX t3_first_preagg ON t3_first
    USING sift_preagg (bucket_id, date_trunc('month', event_date::timestamp))
    WITH (base = 't3_first_col', unnest = 'items', dims = 'k1', measures = 'avg(val), count(val), per_fact', granularity = 'granule')
    WHERE deleted_at IS NULL;

CREATE INDEX t3_last_col ON t3_last USING sift_col (id, bucket_id, event_date, items, deleted_at)
    WITH (key_order = 'bucket_id, event_date', paths = 'items[]{k1 astext, val float8}', preagg = 'off');
CREATE INDEX t3_last_preagg ON t3_last
    USING sift_preagg (bucket_id, date_trunc('month', event_date::timestamp))
    WITH (base = 't3_last_col', unnest = 'items', dims = 'k1', measures = 'avg(val), count(val), per_fact', granularity = 'granule')
    WHERE deleted_at IS NULL;

VACUUM ANALYZE t3_first;
VACUUM ANALYZE t3_last;

-- Invalidate first granule of t3_first vs last granule of t3_last without refreshing preagg.
DELETE FROM t3_first WHERE id = 1;
DELETE FROM t3_last WHERE id = 2048;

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

CREATE OR REPLACE FUNCTION pg_temp.preagg_grans(tbl text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    m text[];
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE format($q$
        EXPLAIN (ANALYZE, FORMAT JSON)
        WITH per_fact AS (
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   it.k1 AS c1, avg(it.val) AS v, count(it.val) AS n
            FROM %I f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
              AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
            GROUP BY 1, 2, 3
        )
        SELECT dt, c1, avg(v) AS avg_v, sum(n) AS total_n, count(*) AS cnt
        FROM per_fact
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$, tbl) INTO j;
    m := regexp_match(j::text, '"Pre-Aggregated Granules": ([0-9]+)');
    RETURN COALESCE(m[1]::int, 0);
END $$;

SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, avg(it.val) AS v, count(it.val) AS n
        FROM t3_first f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3
    )
    SELECT dt, c1, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS cnt
    FROM per_fact GROUP BY 1, 2 ORDER BY 1, 2
$$) AS first_invalid_parity;

SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, avg(it.val) AS v, count(it.val) AS n
        FROM t3_last f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-03-31' AND it.val IS NOT NULL
        GROUP BY 1, 2, 3
    )
    SELECT dt, c1, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS cnt
    FROM per_fact GROUP BY 1, 2 ORDER BY 1, 2
$$) AS last_invalid_parity;

SELECT g_first = 3 AS first_has_coverage,
       g_last = 3 AS last_has_coverage,
       g_first = g_last AS equal_stored_coverage
FROM (
    SELECT pg_temp.preagg_grans('t3_first') AS g_first,
           pg_temp.preagg_grans('t3_last') AS g_last
) s;

RESET sift.test_limits;
DROP TABLE t3_last;
DROP TABLE t3_first;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
