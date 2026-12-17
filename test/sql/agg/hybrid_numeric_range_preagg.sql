-- Wave 9 Track 1B (T1-5): Hybrid interior/boundary preagg execution on non-temporal
-- numeric and key ranges (int4, int8, float8).
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE t1b_num (
    seq_id    int4 NOT NULL,
    bucket_id int4 NOT NULL,
    big_key   int8 NOT NULL,
    metric_f8 float8 NOT NULL,
    amount    int4 NOT NULL
);

INSERT INTO t1b_num
SELECT g,
       (g % 8) + 1,
       g::int8 * 10,
       (g::float8) * 0.5,
       (g * 19) % 100
FROM generate_series(1, 20000) g;

CREATE INDEX t1b_num_col ON t1b_num
    USING sift_col (seq_id, bucket_id, big_key, metric_f8, amount)
    WITH (key_order = 'seq_id');

-- Preagg only on bucket_id (seq_id, big_key, metric_f8 are NOT cube dimensions)
CREATE INDEX t1b_num_pa ON t1b_num
    USING sift_preagg (bucket_id) INCLUDE (amount)
    WITH (measures = 'count(*), sum(amount)', granularity = 'granule', base = 't1b_num_col');

VACUUM ANALYZE t1b_num;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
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

-- 5a. int4 range spanning interior + boundary granules
SELECT pg_temp.check_parity($$
    SELECT bucket_id, count(*), sum(amount)
    FROM t1b_num
    WHERE seq_id >= 1500 AND seq_id <= 18500
    GROUP BY 1 ORDER BY 1
$$) AS int4_range_parity;

SELECT (p ~ 'Sift.*Aggregate') AS uses_sift_agg,
       (p ~ '"Derived Index": "t1b_num_pa"') AS picks_pa,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg_int4
FROM (
    SELECT pg_temp.plan_json($$
        SELECT bucket_id, count(*), sum(amount)
        FROM t1b_num
        WHERE seq_id >= 1500 AND seq_id <= 18500
        GROUP BY 1
    $$) AS p
) q;

-- 5b. int8 range spanning interior + boundary granules
SELECT pg_temp.check_parity($$
    SELECT bucket_id, count(*), sum(amount)
    FROM t1b_num
    WHERE big_key > 20000 AND big_key < 180000
    GROUP BY 1 ORDER BY 1
$$) AS int8_range_parity;

SELECT (p ~ '"Derived Index": "t1b_num_pa"') AS picks_pa_int8,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg_int8
FROM (
    SELECT pg_temp.plan_json($$
        SELECT bucket_id, count(*), sum(amount)
        FROM t1b_num
        WHERE big_key > 20000 AND big_key < 180000
        GROUP BY 1
    $$) AS p
) q;

-- 5c. float8 range spanning interior + boundary granules
SELECT pg_temp.check_parity($$
    SELECT bucket_id, count(*), sum(amount)
    FROM t1b_num
    WHERE metric_f8 >= 1000.5 AND metric_f8 <= 9000.5
    GROUP BY 1 ORDER BY 1
$$) AS f8_range_parity;

SELECT (p ~ '"Derived Index": "t1b_num_pa"') AS picks_pa_f8,
       (p ~ '"Answered From Stored Aggregates": [1-9]') AS uses_preagg_f8
FROM (
    SELECT pg_temp.plan_json($$
        SELECT bucket_id, count(*), sum(amount)
        FROM t1b_num
        WHERE metric_f8 >= 1000.5 AND metric_f8 <= 9000.5
        GROUP BY 1
    $$) AS p
) q;

DROP TABLE t1b_num;
DROP EXTENSION pg_sift;
