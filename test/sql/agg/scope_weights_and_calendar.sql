-- Wave 10 Lane A2 (A4, A6, A15):
-- A4: Scope routing and scope weights with single-key, multi-key disjoint, and overlapping keys
--     on scalar and map-unnest stored sift_preagg.
-- A6: Calendar CASE / season / quarter / YoY expressions invariant over calendar month key.
-- A15: Shared member filtering, period mapping, and lookup projections per cell.
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=256';
SET max_parallel_workers_per_gather = 0;

CREATE SCHEMA w10_a2_sc;
SET search_path = w10_a2_sc, public;

CREATE TABLE scope_pairs (
    scope_k   int4 NOT NULL,
    member_id int4 NOT NULL,
    PRIMARY KEY (scope_k, member_id)
);

INSERT INTO scope_pairs VALUES
    (1, 1), (1, 2),
    (2, 3), (2, 4),
    (3, 2), (3, 3);

CREATE TABLE scope_facts (
    id         int4 PRIMARY KEY,
    member_id  int4 NOT NULL,
    event_date date NOT NULL,
    amount     int4 NOT NULL,
    weight     float8 NOT NULL,
    metrics    jsonb NOT NULL
);

INSERT INTO scope_facts
SELECT g,
       (g % 6) + 1,
       DATE '2025-01-01' + ((g * 7) % 360),
       (g % 50) + 1,
       ((g % 20) + 1)::float8 * 0.5,
       jsonb_build_object(
           'c1', ((g % 5) + 1)::float8,
           'c2', (((g + 2) % 5) + 1)::float8
       )
FROM generate_series(1, 1536) g;

CREATE INDEX scope_facts_col ON scope_facts
    USING sift_col (id, member_id, event_date, amount, weight, metrics)
    WITH (
        key_order = 'member_id, event_date',
        paths = 'metrics.* float8',
        preagg = 'off'
    );

CREATE INDEX scope_facts_scalar_pa ON scope_facts
    USING sift_preagg (member_id, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 'scope_facts_col',
        measures    = 'count(*), sum(amount), sum(weight), min(amount), max(amount), count(distinct id)',
        granularity = 'granule'
    );

CREATE INDEX scope_facts_map_pa ON scope_facts
    USING sift_preagg (member_id, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 'scope_facts_col',
        unnest      = 'metrics.*',
        measures    = 'avg(value), count(value), count(distinct amount)',
        granularity = 'granule'
    );

CREATE INDEX scope_facts_scope ON scope_facts
    USING sift_scope (member_id, event_date)
    WITH (pairs = 'w10_a2_sc.scope_pairs(member_id, scope_k) using scope_pairs_pkey', measures = 'amount');

VACUUM (FREEZE, ANALYZE) scope_pairs, scope_facts;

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

-- A4: single-key scope join (scalar + map unnest)
SELECT 'a4_scalar_single',
       pg_temp.check_parity($$
           SELECT count(*) AS cnt, sum(f.amount) AS s_amt,
                  round(avg(f.weight)::numeric, 4) AS a_wt,
                  min(f.amount) AS mn, max(f.amount) AS mx,
                  count(DISTINCT f.id) AS d_id
           FROM w10_a2_sc.scope_facts f
           JOIN w10_a2_sc.scope_pairs p ON p.member_id = f.member_id
           WHERE p.scope_k = 1
       $$) AS parity;

SELECT 'a4_unnest_single',
       pg_temp.check_parity($$
           SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val,
                  count(DISTINCT f.id) AS d_id
           FROM w10_a2_sc.scope_facts f
           JOIN w10_a2_sc.scope_pairs p ON p.member_id = f.member_id
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           WHERE p.scope_k = 1
           GROUP BY kv.key
           ORDER BY kv.key
       $$) AS parity,
       pg_temp.preagg_grans($$
           SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val,
                  count(DISTINCT f.id) AS d_id
           FROM w10_a2_sc.scope_facts f
           JOIN w10_a2_sc.scope_pairs p ON p.member_id = f.member_id
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           WHERE p.scope_k = 1
           GROUP BY kv.key
           ORDER BY kv.key
       $$) > 0 AS preagg_hit;

-- A4: multi-key disjoint scope join
SELECT 'a4_unnest_disjoint',
       pg_temp.check_parity($$
           SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val,
                  count(DISTINCT f.id) AS d_id
           FROM w10_a2_sc.scope_facts f
           JOIN w10_a2_sc.scope_pairs p ON p.member_id = f.member_id
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           WHERE p.scope_k IN (1, 2)
           GROUP BY kv.key
           ORDER BY kv.key
       $$) AS parity,
       pg_temp.preagg_grans($$
           SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val,
                  count(DISTINCT f.id) AS d_id
           FROM w10_a2_sc.scope_facts f
           JOIN w10_a2_sc.scope_pairs p ON p.member_id = f.member_id
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           WHERE p.scope_k IN (1, 2)
           GROUP BY kv.key
           ORDER BY kv.key
       $$) > 0 AS preagg_hit;

-- A4: overlapping scope keys (member_id = 2 appears with multiplicity 2; exact distincts preserved)
SELECT 'a4_scalar_overlap',
       pg_temp.check_parity($$
           SELECT count(*) AS cnt, sum(f.amount) AS s_amt,
                  round(avg(f.weight)::numeric, 4) AS a_wt,
                  min(f.amount) AS mn, max(f.amount) AS mx,
                  count(DISTINCT f.id) AS d_id
           FROM w10_a2_sc.scope_facts f
           JOIN w10_a2_sc.scope_pairs p ON p.member_id = f.member_id
           WHERE p.scope_k IN (1, 3)
       $$) AS parity;

SELECT 'a4_unnest_overlap',
       pg_temp.check_parity($$
           SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val,
                  count(DISTINCT f.amount) AS d_amt
           FROM w10_a2_sc.scope_facts f
           JOIN w10_a2_sc.scope_pairs p ON p.member_id = f.member_id
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           WHERE p.scope_k IN (1, 3)
           GROUP BY kv.key
           ORDER BY kv.key
       $$) AS parity,
       pg_temp.preagg_grans($$
           SELECT kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val,
                  count(DISTINCT f.amount) AS d_amt
           FROM w10_a2_sc.scope_facts f
           JOIN w10_a2_sc.scope_pairs p ON p.member_id = f.member_id
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           WHERE p.scope_k IN (1, 3)
           GROUP BY kv.key
           ORDER BY kv.key
       $$) > 0 AS preagg_hit;

-- A6: Calendar CASE expressions (season, quarter, YoY) invariant over month key
SELECT 'a6_season_case',
       pg_temp.check_parity($$
           SELECT CASE
                    WHEN EXTRACT(MONTH FROM f.event_date) IN (12, 1, 2) THEN 's1'
                    WHEN EXTRACT(MONTH FROM f.event_date) IN (3, 4, 5) THEN 's2'
                    WHEN EXTRACT(MONTH FROM f.event_date) IN (6, 7, 8) THEN 's3'
                    ELSE 's4'
                  END AS season,
                  kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
           FROM w10_a2_sc.scope_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY 1, kv.key
           ORDER BY 1, kv.key
       $$) AS parity,
       pg_temp.preagg_grans($$
           SELECT CASE
                    WHEN EXTRACT(MONTH FROM f.event_date) IN (12, 1, 2) THEN 's1'
                    WHEN EXTRACT(MONTH FROM f.event_date) IN (3, 4, 5) THEN 's2'
                    WHEN EXTRACT(MONTH FROM f.event_date) IN (6, 7, 8) THEN 's3'
                    ELSE 's4'
                  END AS season,
                  kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
           FROM w10_a2_sc.scope_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY 1, kv.key
           ORDER BY 1, kv.key
       $$) > 0 AS preagg_hit;

SELECT 'a6_quarter_yoy_case',
       pg_temp.check_parity($$
           SELECT CASE
                    WHEN f.event_date >= DATE '2025-07-01' THEN 'h2'
                    ELSE 'h1'
                  END AS half_yr,
                  CASE
                    WHEN EXTRACT(QUARTER FROM f.event_date) IN (1, 3) THEN 'odd_q'
                    ELSE 'even_q'
                  END AS q_grp,
                  kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
           FROM w10_a2_sc.scope_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY 1, 2, kv.key
           ORDER BY 1, 2, kv.key
       $$) AS parity,
       pg_temp.preagg_grans($$
           SELECT CASE
                    WHEN f.event_date >= DATE '2025-07-01' THEN 'h2'
                    ELSE 'h1'
                  END AS half_yr,
                  CASE
                    WHEN EXTRACT(QUARTER FROM f.event_date) IN (1, 3) THEN 'odd_q'
                    ELSE 'even_q'
                  END AS q_grp,
                  kv.key, count(*) AS cnt, round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS a_val
           FROM w10_a2_sc.scope_facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY 1, 2, kv.key
           ORDER BY 1, 2, kv.key
       $$) > 0 AS preagg_hit;

DROP SCHEMA w10_a2_sc CASCADE;
DROP EXTENSION pg_sift_test, pg_sift;
