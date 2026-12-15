-- Wave 10 Lane A2 (A12, A13):
-- A12: Direct distinct set sharing across multiple filtered COUNT(DISTINCT) aggregates.
-- A13: Compiled bucket filter masks accumulating directly across boundary and NULL bucket values.
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=256';
SET max_parallel_workers_per_gather = 0;

CREATE SCHEMA w10_a2_db;
SET search_path = w10_a2_db, public;

CREATE TABLE bin_facts (
    id         int4 PRIMARY KEY,
    part_k     int4 NOT NULL,
    event_date date NOT NULL,
    metrics    jsonb NOT NULL
);

INSERT INTO bin_facts
SELECT g,
       (g % 4) + 1,
       DATE '2025-01-01' + ((g - 1) / 32),
       jsonb_build_object(
           'c1', CASE (g % 6)
                   WHEN 0 THEN to_jsonb(1.0::float8)
                   WHEN 1 THEN to_jsonb(2.0::float8)
                   WHEN 2 THEN to_jsonb(3.0::float8)
                   WHEN 3 THEN to_jsonb(4.0::float8)
                   WHEN 4 THEN to_jsonb(5.0::float8)
                   ELSE 'null'::jsonb
                 END,
           'c2', CASE ((g + 2) % 6)
                   WHEN 0 THEN to_jsonb(1.0::float8)
                   WHEN 1 THEN to_jsonb(2.0::float8)
                   WHEN 2 THEN to_jsonb(3.0::float8)
                   WHEN 3 THEN to_jsonb(4.0::float8)
                   WHEN 4 THEN to_jsonb(5.0::float8)
                   ELSE 'null'::jsonb
                 END
       )
FROM generate_series(1, 1536) g;

CREATE INDEX bin_facts_col ON bin_facts
    USING sift_col (id, part_k, event_date, metrics)
    WITH (
        key_order = 'event_date, part_k',
        paths = 'metrics.* float8',
        buckets = 'metrics.*: [2.0, 4.0]'
    );

VACUUM (FREEZE, ANALYZE) bin_facts;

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

-- A12: avg-only vs 1 distinct vs multi filtered distincts
SELECT 'a12_avg_only',
       pg_temp.check_parity($$
           SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
           FROM w10_a2_db.bin_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key ORDER BY kv.key
       $$) AS parity,
       pg_temp.preagg_grans($$
           SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
           FROM w10_a2_db.bin_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key ORDER BY kv.key
       $$) > 0 AS preagg_hit;

SELECT 'a12_one_distinct',
       pg_temp.check_parity($$
           SELECT kv.key, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val,
                  count(DISTINCT f.id) AS d_all
           FROM w10_a2_db.bin_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key ORDER BY kv.key
       $$) AS parity,
       pg_temp.preagg_grans($$
           SELECT kv.key, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val,
                  count(DISTINCT f.id) AS d_all
           FROM w10_a2_db.bin_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key ORDER BY kv.key
       $$) > 0 AS preagg_hit;

SELECT 'a12_multi_filtered_distincts',
       pg_temp.check_parity($$
           SELECT kv.key,
                  round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val,
                  count(DISTINCT f.id) AS d_all,
                  count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 4.0) AS d_hi,
                  count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 <= 2.0) AS d_lo,
                  count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 IS NULL) AS d_null
           FROM w10_a2_db.bin_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key ORDER BY kv.key
       $$) AS parity,
       pg_temp.preagg_grans($$
           SELECT kv.key,
                  round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val,
                  count(DISTINCT f.id) AS d_all,
                  count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 4.0) AS d_hi,
                  count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 <= 2.0) AS d_lo,
                  count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 IS NULL) AS d_null
           FROM w10_a2_db.bin_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key ORDER BY kv.key
       $$) > 0 AS preagg_hit;

-- A13: Bucket filter masks across boundary and NULL values
SELECT 'a13_bucket_boundaries_and_nulls',
       pg_temp.check_parity($$
           SELECT kv.key,
                  count(*) AS n_all,
                  count((kv.value #>> '{}')::float8) AS n_nonnull,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 < 2.0) AS n_lt2,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 <= 2.0) AS n_le2,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 = 2.0) AS n_eq2,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 > 2.0 AND (kv.value #>> '{}')::float8 < 4.0) AS n_mid,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 = 4.0) AS n_eq4,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 >= 4.0) AS n_ge4,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 > 4.0) AS n_gt4,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 IS NULL) AS n_null,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 IS NOT NULL) AS n_notnull
           FROM w10_a2_db.bin_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key ORDER BY kv.key
       $$) AS parity,
       pg_temp.preagg_grans($$
           SELECT kv.key,
                  count(*) AS n_all,
                  count((kv.value #>> '{}')::float8) AS n_nonnull,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 < 2.0) AS n_lt2,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 <= 2.0) AS n_le2,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 = 2.0) AS n_eq2,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 > 2.0 AND (kv.value #>> '{}')::float8 < 4.0) AS n_mid,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 = 4.0) AS n_eq4,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 >= 4.0) AS n_ge4,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 > 4.0) AS n_gt4,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 IS NULL) AS n_null,
                  count(*) FILTER (WHERE (kv.value #>> '{}')::float8 IS NOT NULL) AS n_notnull
           FROM w10_a2_db.bin_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key ORDER BY kv.key
       $$) > 0 AS preagg_hit;

DROP SCHEMA w10_a2_db CASCADE;
DROP EXTENSION pg_sift_test, pg_sift;
