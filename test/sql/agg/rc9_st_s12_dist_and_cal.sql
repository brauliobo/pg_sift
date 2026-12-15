-- RC9 Storage Consolidation Lanes S1 + S2:
--   S1: Proven count(DISTINCT id) -> count(*) rewrite for JSONB map unnests
--       (int4 PK, text/uuid UNIQUE NOT NULL, filtered bucket counts, 1:1 dim join)
--       with strict safety rejections (many-to-one key remap, dropped map key,
--       ROLLUP, nullable/non-unique ID, recordset/array, fan-out join).
--   S2: Shared day -> month calendar refinement for map-unnest & two-level binders
--       across granules crossing month boundaries, partial-month filters, and
--       multi-preagg selection (selecting the matching calendar index).
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=256';
SET max_parallel_workers_per_gather = 0;

CREATE TEMP TABLE facts (
    id         int4 PRIMARY KEY,
    uid        text NOT NULL UNIQUE,
    u_uuid     uuid NOT NULL UNIQUE,
    null_id    int4,
    nonuniq_id int4 NOT NULL,
    entity_id  int4 NOT NULL,
    ts         date NOT NULL,
    ts_t       timestamp NOT NULL,
    metrics    jsonb NOT NULL,
    entries    jsonb NOT NULL CHECK (jsonb_typeof(entries) = 'array')
);
CREATE UNIQUE INDEX facts_null_id_uq ON facts (null_id);

CREATE TEMP TABLE dim_entities (
    id   int4 PRIMARY KEY,
    grp  text NOT NULL
);
INSERT INTO dim_entities VALUES (1, 'g1'), (2, 'g2'), (3, 'g3'), (4, 'g4');

CREATE TEMP TABLE dim_map (
    entity_id int4 NOT NULL,
    tag       text NOT NULL
);
INSERT INTO dim_map VALUES
    (1, 't1'), (1, 't2'),
    (2, 't1'), (2, 't2'),
    (3, 't1'),
    (4, 't1');

INSERT INTO facts
SELECT g,
       'u' || g,
       md5(g::text)::uuid,
       CASE WHEN g % 5 = 0 THEN NULL ELSE g END,
       (g % 20) + 1,
       (g % 4) + 1,
       DATE '2025-01-01' + ((g - 1) / 16),
       (DATE '2025-01-01' + ((g - 1) / 16))::timestamp + ((g % 24) * interval '1 hour'),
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
       ),
       jsonb_build_array(
           jsonb_build_object('k1', 'a' || ((g % 3) + 1), 'val', ((g % 5) + 1)::float8),
           jsonb_build_object('k1', 'a' || ((g % 3) + 1), 'val', (((g + 1) % 5) + 1)::float8)
       )
FROM generate_series(1, 1024) g;

CREATE INDEX facts_col ON facts
    USING sift_col (id, uid, u_uuid, null_id, nonuniq_id, entity_id, ts, ts_t, metrics, entries)
    WITH (
        key_order = 'ts, entity_id',
        paths = 'metrics.* float8, entries[]{k1 astext, val float8}',
        preagg = 'off'
    );

-- Daily map preaggs WITHOUT any distinct columns (only avg/count/buckets)
CREATE INDEX facts_kv_day_pa ON facts
    USING sift_preagg (entity_id, date_trunc('day', ts::timestamp))
    WITH (
        base = 'facts_col',
        unnest = 'metrics.*',
        measures = 'avg(value), count(value), buckets(value, 2.0, 4.0)',
        granularity = 'granule'
    );

CREATE INDEX facts_kv_ts_day_pa ON facts
    USING sift_preagg (entity_id, date_trunc('day', ts_t))
    WITH (
        base = 'facts_col',
        unnest = 'metrics.*',
        measures = 'avg(value), count(value), buckets(value, 2.0, 4.0)',
        granularity = 'granule'
    );

-- Daily two-level per-fact preagg
CREATE INDEX facts_entries_day_pa ON facts
    USING sift_preagg (entity_id, date_trunc('day', ts::timestamp))
    WITH (
        base = 'facts_col',
        unnest = 'entries',
        dims = 'k1',
        measures = 'avg(val), count(val), per_fact',
        granularity = 'granule'
    );

VACUUM ANALYZE facts, dim_entities, dim_map;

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

CREATE OR REPLACE FUNCTION pg_temp.map_preagg_status(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    n jsonb;
    g jsonb;
    preagg int;
    scanned int;
    idx text;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, FORMAT JSON) ' || q INTO j;
    n := jsonb_path_query_first(j, 'lax $.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    g := n -> 'Sift' -> 'Granules';
    preagg := COALESCE((g ->> 'Answered From Stored Aggregates')::int, 0);
    scanned := COALESCE((g ->> 'Scanned')::int, 0);
    idx := COALESCE(n ->> 'Derived Index', 'none');
    RETURN CASE WHEN preagg > 0 AND scanned = 0 THEN 'HIT(' || idx || ',0_SCANNED)'
                ELSE 'MISS(idx=' || idx || ',preagg=' || preagg || ',scanned=' || scanned || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.two_preagg_status(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    n jsonb;
    inner_g jsonb;
    preagg int;
    arms int;
    scanned int;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, FORMAT JSON) ' || q INTO j;
    n := jsonb_path_query_first(j, 'lax $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
    inner_g := jsonb_path_query_first(n, 'lax $.** ? (@."Custom Plan Provider" == "Sift Aggregate")') -> 'Sift' -> 'Granules';
    preagg := COALESCE((n ->> 'Pre-Aggregated Granules')::int, 0);
    arms := COALESCE((n ->> 'Stored Preaggregate Arms')::int, 0);
    scanned := COALESCE((inner_g ->> 'Scanned')::int, 0);
    RETURN CASE WHEN preagg > 0 AND arms > 0 AND scanned = 0 THEN 'HIT(0_SCANNED)'
                ELSE 'MISS(preagg=' || preagg || ',arms=' || arms || ',scanned=' || scanned || ')' END;
END $$;

-- ============================================================================
-- S1 Positive: sift_preagg WITHOUT distinct columns serves count(DISTINCT id)
-- and filtered bucket counts with Pre-Aggregated Granules > 0, 0 scanned
-- ============================================================================
SELECT 's1_int4_pk_buckets' AS case_name,
       pg_temp.check_parity($$
           SELECT kv.key,
                  count(DISTINCT f.id) AS d_all,
                  count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 4.0) AS d_hi,
                  count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 <= 2.0) AS d_lo,
                  count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 IS NULL) AS d_null
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key ORDER BY kv.key
       $$) AS parity,
       pg_temp.map_preagg_status($$
           SELECT kv.key,
                  count(DISTINCT f.id) AS d_all,
                  count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 4.0) AS d_hi,
                  count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 <= 2.0) AS d_lo,
                  count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 IS NULL) AS d_null
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key
       $$) AS plan;

SELECT 's1_each_text_pk' AS case_name,
       pg_temp.check_parity($$
           SELECT kv.key,
                  count(DISTINCT f.id) AS d_all,
                  count(DISTINCT f.id) FILTER (WHERE kv.value::float8 >= 4.0) AS d_hi
           FROM facts f
           CROSS JOIN LATERAL jsonb_each_text(f.metrics) AS kv(key, value)
           GROUP BY kv.key ORDER BY kv.key
       $$) AS parity,
       pg_temp.map_preagg_status($$
           SELECT kv.key,
                  count(DISTINCT f.id) AS d_all,
                  count(DISTINCT f.id) FILTER (WHERE kv.value::float8 >= 4.0) AS d_hi
           FROM facts f
           CROSS JOIN LATERAL jsonb_each_text(f.metrics) AS kv(key, value)
           GROUP BY kv.key
       $$) AS plan;

SELECT 's1_text_unique_buckets' AS case_name,
       pg_temp.check_parity($$
           SELECT kv.key,
                  count(DISTINCT f.uid) AS d_all,
                  count(DISTINCT f.uid) FILTER (WHERE (kv.value #>> '{}')::float8 >= 4.0) AS d_hi,
                  count(DISTINCT f.uid) FILTER (WHERE (kv.value #>> '{}')::float8 <= 2.0) AS d_lo,
                  count(DISTINCT f.uid) FILTER (WHERE (kv.value #>> '{}')::float8 IS NULL) AS d_null
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key ORDER BY kv.key
       $$) AS parity,
       pg_temp.map_preagg_status($$
           SELECT kv.key,
                  count(DISTINCT f.uid) AS d_all,
                  count(DISTINCT f.uid) FILTER (WHERE (kv.value #>> '{}')::float8 >= 4.0) AS d_hi,
                  count(DISTINCT f.uid) FILTER (WHERE (kv.value #>> '{}')::float8 <= 2.0) AS d_lo,
                  count(DISTINCT f.uid) FILTER (WHERE (kv.value #>> '{}')::float8 IS NULL) AS d_null
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key
       $$) AS plan;

SELECT 's1_uuid_unique_buckets' AS case_name,
       pg_temp.check_parity($$
           SELECT kv.key,
                  count(DISTINCT f.u_uuid) AS d_all,
                  count(DISTINCT f.u_uuid) FILTER (WHERE (kv.value #>> '{}')::float8 >= 4.0) AS d_hi
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key ORDER BY kv.key
       $$) AS parity,
       pg_temp.map_preagg_status($$
           SELECT kv.key,
                  count(DISTINCT f.u_uuid) AS d_all,
                  count(DISTINCT f.u_uuid) FILTER (WHERE (kv.value #>> '{}')::float8 >= 4.0) AS d_hi
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key
       $$) AS plan;

SELECT 's1_1to1_dim_join' AS case_name,
       pg_temp.check_parity($$
           SELECT d.grp, kv.key,
                  count(DISTINCT f.id) AS d_all,
                  count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 4.0) AS d_hi
           FROM facts f
           JOIN dim_entities d ON d.id = f.entity_id
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY d.grp, kv.key ORDER BY d.grp, kv.key
       $$) AS parity,
       pg_temp.map_preagg_status($$
           SELECT d.grp, kv.key,
                  count(DISTINCT f.id) AS d_all,
                  count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 4.0) AS d_hi
           FROM facts f
           JOIN dim_entities d ON d.id = f.entity_id
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY d.grp, kv.key
       $$) AS plan;

-- ============================================================================
-- S1 Negative Safety: must NOT falsely rewrite, exact PG parity
-- ============================================================================
SELECT 's1_neg_many_to_one_remap' AS case_name,
       pg_temp.check_parity($$
           SELECT CASE WHEN kv.key IN ('c1', 'c2') THEN 'both' ELSE kv.key END AS k,
                  count(DISTINCT f.id) AS d_all
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY 1 ORDER BY 1
       $$) AS parity,
       pg_temp.map_preagg_status($$
           SELECT CASE WHEN kv.key IN ('c1', 'c2') THEN 'both' ELSE kv.key END AS k,
                  count(DISTINCT f.id) AS d_all
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY 1
       $$) AS plan;

SELECT 's1_neg_dropped_map_key' AS case_name,
       pg_temp.check_parity($$
           SELECT f.entity_id, count(DISTINCT f.id) AS d_all
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY f.entity_id ORDER BY f.entity_id
       $$) AS parity,
       pg_temp.map_preagg_status($$
           SELECT f.entity_id, count(DISTINCT f.id) AS d_all
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY f.entity_id
       $$) AS plan;

SELECT 's1_neg_rollup_drops_key' AS case_name,
       pg_temp.check_parity($$
           SELECT kv.key, count(DISTINCT f.id) AS d_all
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY ROLLUP (kv.key) ORDER BY kv.key NULLS LAST
       $$) AS parity,
       pg_temp.map_preagg_status($$
           SELECT kv.key, count(DISTINCT f.id) AS d_all
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY ROLLUP (kv.key)
       $$) AS plan;

SELECT 's1_neg_nullable_id' AS case_name,
       pg_temp.check_parity($$
           SELECT kv.key, count(DISTINCT f.null_id) AS d_all
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key ORDER BY kv.key
       $$) AS parity,
       pg_temp.map_preagg_status($$
           SELECT kv.key, count(DISTINCT f.null_id) AS d_all
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key
       $$) AS plan;

SELECT 's1_neg_nonuniq_id' AS case_name,
       pg_temp.check_parity($$
           SELECT kv.key, count(DISTINCT f.nonuniq_id) AS d_all
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key ORDER BY kv.key
       $$) AS parity,
       pg_temp.map_preagg_status($$
           SELECT kv.key, count(DISTINCT f.nonuniq_id) AS d_all
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key
       $$) AS plan;

SELECT 's1_neg_recordset_nonuniq_elem' AS case_name,
       pg_temp.check_parity($$
           SELECT it.k1, count(DISTINCT f.id) AS d_all
           FROM facts f
           CROSS JOIN LATERAL jsonb_to_recordset(f.entries) AS it(k1 text, val float8)
           GROUP BY it.k1 ORDER BY it.k1
       $$) AS parity,
       pg_temp.map_preagg_status($$
           SELECT it.k1, count(DISTINCT f.id) AS d_all
           FROM facts f
           CROSS JOIN LATERAL jsonb_to_recordset(f.entries) AS it(k1 text, val float8)
           GROUP BY it.k1
       $$) AS plan;

SELECT 's1_neg_fanout_join' AS case_name,
       pg_temp.check_parity($$
           SELECT kv.key, count(DISTINCT f.id) AS d_all
           FROM facts f
           JOIN dim_map dm ON dm.entity_id = f.entity_id
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key ORDER BY kv.key
       $$) AS parity,
       pg_temp.map_preagg_status($$
           SELECT kv.key, count(DISTINCT f.id) AS d_all
           FROM facts f
           JOIN dim_map dm ON dm.entity_id = f.entity_id
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY kv.key
       $$) AS plan;

-- ============================================================================
-- S2: Shared day -> month calendar refinement across month-boundary granules,
-- partial-month filters, and multi-preagg selection (map-unnest & two-level)
-- ============================================================================
SELECT 's2_map_day_to_month_cross_boundary' AS case_name,
       pg_temp.check_parity($$
           SELECT date_trunc('month', f.ts)::date AS m, kv.key,
                  count(DISTINCT f.id) AS d_all,
                  round(avg((kv.value #>> '{}')::float8)::numeric, 4) AS avg_v
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY 1, 2 ORDER BY 1, 2
       $$) AS parity,
       pg_temp.map_preagg_status($$
           SELECT date_trunc('month', f.ts)::date AS m, kv.key,
                  count(DISTINCT f.id) AS d_all,
                  avg((kv.value #>> '{}')::float8) AS avg_v
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY 1, 2
       $$) AS plan;

SELECT 's2_map_day_to_month_partial_filter' AS case_name,
       pg_temp.check_parity($$
           SELECT date_trunc('month', f.ts)::date AS m, kv.key,
                  count(DISTINCT f.id) AS d_all,
                  count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 4.0) AS d_hi
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           WHERE f.ts >= DATE '2025-01-10' AND f.ts <= DATE '2025-02-15'
           GROUP BY 1, 2 ORDER BY 1, 2
       $$) AS parity,
       pg_temp.map_preagg_status($$
           SELECT date_trunc('month', f.ts)::date AS m, kv.key,
                  count(DISTINCT f.id) AS d_all,
                  count(DISTINCT f.id) FILTER (WHERE (kv.value #>> '{}')::float8 >= 4.0) AS d_hi
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           WHERE f.ts >= DATE '2025-01-10' AND f.ts <= DATE '2025-02-15'
           GROUP BY 1, 2
       $$) AS plan;

SELECT 's2_map_ts_day_to_month_multi_preagg' AS case_name,
       pg_temp.check_parity($$
           SELECT date_trunc('month', f.ts_t) AS m, kv.key,
                  count(DISTINCT f.id) AS d_all
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY 1, 2 ORDER BY 1, 2
       $$) AS parity,
       pg_temp.map_preagg_status($$
           SELECT date_trunc('month', f.ts_t) AS m, kv.key,
                  count(DISTINCT f.id) AS d_all
           FROM facts f
           CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
           GROUP BY 1, 2
       $$) AS plan;

SELECT 's2_two_day_to_month_cross_boundary' AS case_name,
       pg_temp.check_parity($$
           WITH per_fact AS (
               SELECT f.id, date_trunc('month', f.ts)::date AS m, it.k1, avg(it.val) AS v
               FROM facts f
               CROSS JOIN LATERAL jsonb_to_recordset(f.entries) AS it(k1 text, val float8)
               WHERE it.val IS NOT NULL
               GROUP BY 1, 2, 3
           )
           SELECT m, k1, round(avg(v)::numeric, 4) AS avg_v, count(*) AS cnt
           FROM per_fact GROUP BY 1, 2 ORDER BY 1, 2
       $$) AS parity,
       pg_temp.two_preagg_status($$
           WITH per_fact AS (
               SELECT f.id, date_trunc('month', f.ts)::date AS m, it.k1, avg(it.val) AS v
               FROM facts f
               CROSS JOIN LATERAL jsonb_to_recordset(f.entries) AS it(k1 text, val float8)
               WHERE it.val IS NOT NULL
               GROUP BY 1, 2, 3
           )
           SELECT m, k1, avg(v) AS avg_v, count(*) AS cnt
           FROM per_fact GROUP BY 1, 2
       $$) AS plan;

SELECT 's2_two_day_to_month_partial_filter' AS case_name,
       pg_temp.check_parity($$
           WITH per_fact AS (
               SELECT f.id, date_trunc('month', f.ts)::date AS m, it.k1, avg(it.val) AS v
               FROM facts f
               CROSS JOIN LATERAL jsonb_to_recordset(f.entries) AS it(k1 text, val float8)
               WHERE f.ts >= DATE '2025-01-10' AND f.ts <= DATE '2025-02-15' AND it.val IS NOT NULL
               GROUP BY 1, 2, 3
           )
           SELECT m, k1, round(avg(v)::numeric, 4) AS avg_v, count(*) AS cnt
           FROM per_fact GROUP BY 1, 2 ORDER BY 1, 2
       $$) AS parity,
       pg_temp.two_preagg_status($$
           WITH per_fact AS (
               SELECT f.id, date_trunc('month', f.ts)::date AS m, it.k1, avg(it.val) AS v
               FROM facts f
               CROSS JOIN LATERAL jsonb_to_recordset(f.entries) AS it(k1 text, val float8)
               WHERE f.ts >= DATE '2025-01-10' AND f.ts <= DATE '2025-02-15' AND it.val IS NOT NULL
               GROUP BY 1, 2, 3
           )
           SELECT m, k1, avg(v) AS avg_v, count(*) AS cnt
           FROM per_fact GROUP BY 1, 2
       $$) AS plan;

DROP TABLE facts, dim_entities, dim_map;
DROP EXTENSION pg_sift_test, pg_sift;
