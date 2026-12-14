-- Wave 9 Track 1A (T1-6): Support whole-part summaries (granularity='part') in element
-- and two-level aggregation on multi-granule parts.
-- Asserts 1 whole-part fold per covered part and exact bidirectional EXCEPT ALL parity.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE TEMP TABLE t6_facts (
    id         int4 PRIMARY KEY,
    bucket_id  int4 NOT NULL,
    event_date date NOT NULL,
    metrics    jsonb NOT NULL,
    items      jsonb NOT NULL CHECK (jsonb_typeof(items) = 'array'),
    deleted_at timestamptz
);

INSERT INTO t6_facts
SELECT g,
       (g % 4) + 1,
       DATE '2025-01-01' + (g % 60),
       jsonb_build_object('m1', ((g % 10) + 1)::float8, 'm2', (((g * 3) % 10) + 1)::float8),
       jsonb_build_array(
           jsonb_build_object('k1', 'a' || ((g % 4) + 1), 'val', ((g % 10) + 1)::float8)
       ),
       NULL
FROM generate_series(1, 2048) g;

CREATE INDEX t6_facts_col ON t6_facts USING sift_col (id, bucket_id, event_date, metrics, items, deleted_at)
    WITH (
        key_order = 'bucket_id, event_date',
        paths = 'metrics.* float8, items[]{k1 astext, val float8}',
        preagg = 'off'
    );

-- Default granularity = 'part' (whole-part summary over 4-granule part)
CREATE INDEX t6_metrics_part_preagg ON t6_facts
    USING sift_preagg (bucket_id, date_trunc('month', event_date::timestamp))
    WITH (
        base     = 't6_facts_col',
        unnest   = 'metrics.*',
        measures = 'avg(value), count(value)'
    )
    WHERE deleted_at IS NULL;

CREATE INDEX t6_items_part_preagg ON t6_facts
    USING sift_preagg (bucket_id, date_trunc('month', event_date::timestamp))
    WITH (
        base     = 't6_facts_col',
        unnest   = 'items',
        dims     = 'k1',
        measures = 'avg(val), count(val), per_fact'
    )
    WHERE deleted_at IS NULL;

VACUUM ANALYZE t6_facts;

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

-- 6a. Map element aggregation with default granularity='part'
SELECT pg_temp.check_parity($$
    SELECT f.bucket_id, kv.key, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS avg_v, count(*) AS cnt
    FROM t6_facts f, LATERAL jsonb_each(f.metrics) AS kv(key, value)
    WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
    GROUP BY 1, 2
    ORDER BY 1, 2
$$) AS map_whole_part_parity;

SELECT count(*) > 0 AS map_stats_reset FROM sift._test_read_stats(true);
DO $$
DECLARE r record;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    FOR r IN
        SELECT f.bucket_id, kv.key, avg((kv.value #>> '{}')::float8) AS avg_v, count(*) AS cnt
        FROM t6_facts f, LATERAL jsonb_each(f.metrics) AS kv(key, value)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4)
        GROUP BY 1, 2
    LOOP NULL; END LOOP;
END $$;

SELECT (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_whole_part_folds') = 1 AS map_one_whole_part_fold;

-- 6b. Two-level array aggregation with default granularity='part'
SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               it.k1 AS c1, avg(it.val) AS v, count(it.val) AS n
        FROM t6_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4) AND it.val IS NOT NULL
        GROUP BY 1, 2, 3
    )
    SELECT dt, c1, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS cnt
    FROM per_fact
    GROUP BY 1, 2
    ORDER BY 1, 2
$$) AS two_level_whole_part_parity;

SELECT count(*) > 0 AS two_stats_reset FROM sift._test_read_stats(true);
DO $$
DECLARE r record;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    FOR r IN
        WITH per_fact AS (
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   it.k1 AS c1, avg(it.val) AS v, count(it.val) AS n
            FROM t6_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4) AND it.val IS NOT NULL
            GROUP BY 1, 2, 3
        )
        SELECT dt, c1, avg(v) AS avg_v, sum(n) AS total_n, count(*) AS cnt
        FROM per_fact
        GROUP BY 1, 2
    LOOP NULL; END LOOP;
END $$;

SELECT (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_whole_part_folds') = 1 AS two_level_one_whole_part_fold;

RESET sift.test_limits;
DROP TABLE t6_facts;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
