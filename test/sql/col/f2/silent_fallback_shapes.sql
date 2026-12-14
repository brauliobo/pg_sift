-- Regression test for three silent fallback shapes:
--   2A: 2-hop subscription-scoped 3-arm rollup with dim_mappings subscription_ids override
--   2B: Multi-referenced WITH facts_cte AS (...) joined to all_dates (per=month / per=day)
--       across jsonb_each and jsonb_to_recordset arms
--   2C: EXISTS (SubPlan) over jsonb_to_recordset(payload->'items') LEFT JOIN dim_mappings
--       with payload ? 'mapped' bypass vs unmapped fallback and 4k -> 16k granule pruning
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE sf_dim_entities (
    id int PRIMARY KEY,
    kind text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO sf_dim_entities
SELECT i, CASE WHEN i % 2 = 0 THEN 'type_a' ELSE 'type_b' END
FROM generate_series(1, 32) i;

CREATE TABLE sf_entity_assignments (
    id int PRIMARY KEY,
    subscription_id int NOT NULL,
    entity_id int,
    group_id int,
    deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX sf_ea_direct ON sf_entity_assignments (entity_id, subscription_id) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX sf_ea_group ON sf_entity_assignments (group_id, subscription_id) WHERE deleted_at IS NULL;

CREATE TABLE sf_entity_groups (
    id serial PRIMARY KEY,
    group_id int NOT NULL,
    entity_id int NOT NULL,
    deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX sf_eg_active ON sf_entity_groups (group_id, entity_id) WHERE deleted_at IS NULL;

INSERT INTO sf_entity_groups (group_id, entity_id)
SELECT 1 + (i % 4), i FROM generate_series(1, 24) i;
INSERT INTO sf_entity_assignments (id, subscription_id, entity_id, group_id, deleted_at) VALUES
    (1, 100, 25, NULL, NULL),
    (2, 100, 26, NULL, NULL),
    (3, 100, NULL, 1, NULL),
    (4, 100, NULL, 2, NULL),
    (5, 200, NULL, 3, NULL);

CREATE TABLE sf_dim_mappings (
    id int PRIMARY KEY,
    subscription_ids int[],
    entity_kind text NOT NULL,
    src_cat text NOT NULL,
    src_sub text NOT NULL,
    mapped_cat text,
    mapped_sub text
) WITH (autovacuum_enabled = false);
INSERT INTO sf_dim_mappings VALUES
    (1, '{}'::int[], 'type_a', 'raw_a', 'raw_s1', 'cat_a', 'sub_1'),
    (2, '{}'::int[], 'type_b', 'raw_a', 'raw_s1', 'cat_a', 'sub_1'),
    (3, ARRAY[100],  'type_a', 'raw_a', 'raw_s1', 'cat_override', 'sub_override'),
    (4, '{}'::int[], 'type_a', 'raw_b', 'raw_s2', 'cat_b', 'sub_2'),
    (5, '{}'::int[], 'type_b', 'raw_b', 'raw_s2', 'cat_b', 'sub_2');
-- Pad dim_mappings so tight work_mem exercises keyed_dim probing with ORDER BY subscription_ids override
INSERT INTO sf_dim_mappings
SELECT 10 + g, '{}'::int[], CASE WHEN g % 2 = 0 THEN 'type_a' ELSE 'type_b' END,
       'pad_c_' || (g % 200), 'pad_s_' || g, 'cat_pad_' || (g % 50), 'sub_pad_' || (g % 50)
FROM generate_series(1, 4000) g;
CREATE UNIQUE INDEX sf_dm_uniq
    ON sf_dim_mappings (COALESCE(subscription_ids, '{}'::int[]), entity_kind, src_cat, src_sub);
-- PG 17 lacks B-tree skip scan on sf_dm_uniq's leading COALESCE(subscription_ids, ...) column
CREATE INDEX sf_dm_lookup
    ON sf_dim_mappings (entity_kind, src_cat, src_sub);

-- Small mapping table for Shape 2C (unique and non-unique lookup tests)
CREATE TABLE sf_dim_mappings_2c (
    id int PRIMARY KEY,
    src_cat text NOT NULL,
    src_sub text NOT NULL,
    mapped_cat text
) WITH (autovacuum_enabled = false);
INSERT INTO sf_dim_mappings_2c VALUES
    (1, 'raw_a', 'raw_s1', 'cat_a'),
    (2, 'raw_b', 'raw_s2', 'cat_b');

CREATE TABLE sf_facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    deleted_at timestamp,
    score float8,
    ratings jsonb,
    payload jsonb,
    CONSTRAINT sf_facts_ratings_obj CHECK (jsonb_typeof(ratings) = 'object'),
    CONSTRAINT sf_facts_items_arr CHECK (jsonb_typeof(payload -> 'items') = 'array')
) WITH (autovacuum_enabled = false);

-- 4,096 facts (64 granules of 64 rows): entity_id = 1 (rows 1..128) has pol='neg'; entities 2..32 have pol='pos'
INSERT INTO sf_facts
SELECT
    i,
    1 + ((i - 1) / 128),
    DATE '2025-01-01' + ((i * 7) % 360),
    NULL,
    (5.0 + (i % 5))::float8,
    jsonb_build_object('r1', (5.0 + (i % 5))::float8, 'r2', (4.0 + (i % 6))::float8),
    CASE
        WHEN i <= 128 AND i % 2 = 0 THEN
            jsonb_build_object('mapped', '1', 'items', jsonb_build_array(
                jsonb_build_object('cat', 'cat_a', 'sub', 'sub_1', 'pol', 'neg', 'score', (6.0 + (i % 4))::float8)
            ))
        WHEN i <= 128 THEN
            jsonb_build_object('items', jsonb_build_array(
                jsonb_build_object('cat', 'raw_a', 'sub', 'raw_s1', 'pol', 'neg', 'score', (7.0 + (i % 3))::float8)
            ))
        WHEN i % 3 = 0 THEN
            jsonb_build_object('mapped', '1', 'items', jsonb_build_array(
                jsonb_build_object('cat', 'cat_a', 'sub', 'sub_1', 'pol', 'pos', 'score', (6.0 + (i % 4))::float8)
            ))
        ELSE
            jsonb_build_object('items', jsonb_build_array(
                jsonb_build_object('cat', CASE WHEN i % 5 = 0 THEN 'raw_a' ELSE 'raw_b' END,
                                   'sub', CASE WHEN i % 5 = 0 THEN 'raw_s1' ELSE 'raw_s2' END,
                                   'pol', 'pos', 'score', (7.0 + (i % 3))::float8)
            ))
    END
FROM generate_series(1, 4096) i;

CREATE INDEX sf_facts_btree ON sf_facts (entity_id, event_date);
CREATE INDEX facts_scope_sub ON sf_facts USING sift_col
    (id, entity_id, event_date, deleted_at, score, ratings, payload)
WITH (
    key_order = 'entity_id, event_date',
    paths = 'ratings.* float8, payload.mapped astext, payload.items[]{cat astext, sub astext, pol astext, score float8}',
    scope = 'subscription_id: entity_id -> sf_entity_assignments(entity_id, subscription_id) | sf_entity_assignments(group_id, subscription_id) via sf_entity_groups(group_id, entity_id)'
);
VACUUM (FREEZE, ANALYZE) sf_dim_entities, sf_entity_assignments, sf_entity_groups, sf_dim_mappings, sf_dim_mappings_2c, sf_facts;

-- Helper: verify plan properties and exact EXCEPT ALL parity vs sift.enable_agg = off
CREATE FUNCTION pg_temp.check_shape(
    tag text,
    q text,
    want_two bool,
    min_sift int,
    max_fact_scans int DEFAULT 0,
    max_cte_scans int DEFAULT 0,
    check_zero_heap_bufs bool DEFAULT false,
    want_pruned bool DEFAULT false
) RETURNS TABLE(
    name text,
    plan_ok bool,
    parity_ok bool
) LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    n_two int;
    n_sift int;
    n_fact_scans int;
    n_cte_scans int;
    n_pruned int;
    heap_rereads int;
    diff bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO j;

    WITH RECURSIVE nodes(n) AS (
        SELECT j->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        count(*) FILTER (WHERE n->>'Custom Plan Provider' = 'Sift Two-Level Aggregate')::int,
        count(*) FILTER (WHERE n->>'Custom Plan Provider' IN ('Sift Aggregate', 'Sift Two-Level Aggregate'))::int,
        count(*) FILTER (WHERE n->>'Node Type' IN ('Seq Scan', 'Index Scan', 'Index Only Scan', 'Bitmap Heap Scan')
                           AND n->>'Relation Name' = 'sf_facts')::int,
        count(*) FILTER (WHERE n->>'Node Type' = 'CTE Scan'
                           AND n->>'CTE Name' = 'facts_cte')::int,
        COALESCE(sum(COALESCE((n->'Sift'->'Granules'->>'Pruned By Zone Map')::int, 0)
                   + COALESCE((n->'Sift'->'Granules'->>'Pruned By Skip Index')::int, 0)
                   + COALESCE((n->'Sift'->'Granules'->>'Pruned By Dictionary')::int, 0)), 0)::int,
        COALESCE(sum(COALESCE((n->>'Rows Reread From Heap')::int, 0)), 0)::int
    INTO n_two, n_sift, n_fact_scans, n_cte_scans, n_pruned, heap_rereads
    FROM nodes;

    EXECUTE 'CREATE TEMP TABLE _sf_on ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE _sf_off ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_agg = on;
    SELECT count(*) INTO diff FROM (
        (TABLE _sf_on EXCEPT ALL TABLE _sf_off)
        UNION ALL
        (TABLE _sf_off EXCEPT ALL TABLE _sf_on)
    ) x;
    DROP TABLE _sf_on, _sf_off;

    name := tag;
    parity_ok := (diff = 0);
    plan_ok := (NOT want_two OR n_two >= 1)
           AND (n_sift >= min_sift)
           AND (n_fact_scans <= max_fact_scans)
           AND (n_cte_scans <= max_cte_scans)
           AND (NOT check_zero_heap_bufs OR heap_rereads = 0)
           AND (NOT want_pruned OR n_pruned > 0);
    IF NOT parity_ok THEN
        RAISE NOTICE '% PARITY FAIL: diff=%', tag, diff;
    END IF;
    IF NOT plan_ok THEN
        RAISE NOTICE '% PLAN FAIL: n_two=% n_sift=% n_fact_scans=% n_cte_scans=% n_pruned=% heap_rereads=%',
            tag, n_two, n_sift, n_fact_scans, n_cte_scans, n_pruned, heap_rereads;
    END IF;
    RETURN NEXT;
END $$;

-- =========================================================================
-- Shape 2A: 2-hop subscription-scoped 3-arm rollup + dim_mappings subscription_ids override
-- =========================================================================
-- 2A-1: 3-arm rollup (category + subrating + overall) with 2-hop scope and subscription_ids override under tight work_mem
SET work_mem = '512kB';
SELECT * FROM pg_temp.check_shape(
    '2A_3arm_2hop_sub_override_keyed',
    $q$
    WITH periods AS (
        SELECT * FROM (VALUES
            ('cur',  daterange('2025-07-01', '2025-12-31', '[]')),
            ('prev', daterange('2025-01-01', '2025-06-30', '[]'))
        ) p(period, rng)
    ),
    base_facts AS (
        SELECT f.id, f.entity_id, p.period AS bperiod, e.kind, f.score, f.ratings, f.payload
        FROM sf_facts f
        JOIN periods p ON f.event_date <@ p.rng
        JOIN sf_dim_entities e ON e.id = f.entity_id
        WHERE f.deleted_at IS NULL
          AND f.entity_id IN (
              SELECT ea.entity_id FROM sf_entity_assignments ea
              WHERE ea.deleted_at IS NULL AND ea.subscription_id = 100
              UNION
              SELECT eg.entity_id FROM sf_entity_assignments ea
              JOIN sf_entity_groups eg ON eg.group_id = ea.group_id
              WHERE ea.deleted_at IS NULL AND eg.deleted_at IS NULL AND ea.subscription_id = 100
          )
    ),
    arms AS (
        SELECT bf.id, bf.entity_id, bf.bperiod, 'category'::text AS arm_kind,
               CASE WHEN jsonb_exists(bf.payload, 'mapped') THEN it.cat ELSE rm.mapped_cat END AS k,
               avg(it.score) AS val
        FROM base_facts bf
        CROSS JOIN LATERAL jsonb_to_recordset(bf.payload -> 'items') AS it(cat text, sub text, pol text, score float8)
        LEFT JOIN LATERAL (
            SELECT dm.mapped_cat FROM sf_dim_mappings dm
            WHERE dm.mapped_cat IS NOT NULL
              AND dm.entity_kind = bf.kind AND dm.src_cat = it.cat AND dm.src_sub = it.sub
              AND (COALESCE(dm.subscription_ids, '{}'::int[]) = '{}'::int[] OR 100 = ANY(dm.subscription_ids))
              AND NOT jsonb_exists(bf.payload, 'mapped')
            ORDER BY (100 = ANY(COALESCE(dm.subscription_ids, '{}'::int[]))) DESC
            LIMIT 1
        ) rm ON true
        GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT bf.id, bf.entity_id, bf.bperiod, 'subrating'::text AS arm_kind,
               r.key AS k, avg(r.value::float8) AS val
        FROM base_facts bf
        CROSS JOIN LATERAL jsonb_each_text(bf.ratings) AS r(key, value)
        GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT bf.id, bf.entity_id, bf.bperiod, 'overall'::text AS arm_kind,
               'overall'::text AS k, avg(bf.score) AS val
        FROM base_facts bf
        GROUP BY 1, 2, 3, 4, 5
    )
    SELECT arm_kind, k, bperiod, round(avg(val)::numeric, 6) AS avg_val, count(DISTINCT id) AS cnt
    FROM arms
    GROUP BY 1, 2, 3
    ORDER BY 1, 2 NULLS FIRST, 3
    $q$,
    true, 1, 0, 0
);
RESET work_mem;

-- =========================================================================
-- Shape 2B: Multi-referenced WITH facts_cte AS (...) joined to all_dates (per=month & per=day)
-- =========================================================================
-- 2B-1: per=day
SELECT * FROM pg_temp.check_shape(
    '2B_multiref_cte_per_day',
    $q$
    WITH all_dates AS (
        SELECT d::date AS bucket_date
        FROM generate_series(DATE '2025-01-01', DATE '2025-12-31', INTERVAL '1 day') d
    ),
    facts_cte AS (
        SELECT f.id, f.entity_id, f.event_date AS bucket_date, f.ratings, f.payload
        FROM sf_facts f
        WHERE f.deleted_at IS NULL
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-12-31'
    ),
    arm_each AS (
        SELECT d.bucket_date, r.key AS k, round(avg(r.value::float8)::numeric, 6) AS avg_v, count(r.id) AS cnt
        FROM all_dates d
        LEFT JOIN (
            SELECT f.id, f.bucket_date, r.key, r.value
            FROM facts_cte f
            CROSS JOIN LATERAL jsonb_each_text(f.ratings) r(key, value)
        ) r ON r.bucket_date = d.bucket_date
        GROUP BY 1, 2
    ),
    arm_rec AS (
        SELECT d.bucket_date, it.cat AS k, round(avg(it.score)::numeric, 6) AS avg_v, count(it.id) AS cnt
        FROM all_dates d
        LEFT JOIN (
            SELECT f.id, f.bucket_date, it.cat, it.score
            FROM facts_cte f
            CROSS JOIN LATERAL jsonb_to_recordset(f.payload -> 'items') it(cat text, sub text, pol text, score float8)
        ) it ON it.bucket_date = d.bucket_date
        GROUP BY 1, 2
    )
    SELECT 'each' AS src, * FROM arm_each
    UNION ALL
    SELECT 'rec' AS src, * FROM arm_rec
    ORDER BY 1, 2, 3 NULLS FIRST
    $q$,
    false, 2, 0, 0, true
);

-- 2B-2: per=month
SELECT * FROM pg_temp.check_shape(
    '2B_multiref_cte_per_month',
    $q$
    WITH all_dates AS (
        SELECT d::date AS bucket_date
        FROM generate_series(DATE '2025-01-01', DATE '2025-12-01', INTERVAL '1 month') d
    ),
    facts_cte AS (
        SELECT f.id, f.entity_id, date_trunc('month', f.event_date::timestamp)::date AS bucket_date,
               f.ratings, f.payload
        FROM sf_facts f
        WHERE f.deleted_at IS NULL
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-12-31'
    ),
    arm_each AS (
        SELECT d.bucket_date, r.key AS k, round(avg(r.value::float8)::numeric, 6) AS avg_v, count(r.id) AS cnt
        FROM all_dates d
        LEFT JOIN (
            SELECT f.id, f.bucket_date, r.key, r.value
            FROM facts_cte f
            CROSS JOIN LATERAL jsonb_each_text(f.ratings) r(key, value)
        ) r ON r.bucket_date = d.bucket_date
        GROUP BY 1, 2
    ),
    arm_rec AS (
        SELECT d.bucket_date, it.cat AS k, round(avg(it.score)::numeric, 6) AS avg_v, count(it.id) AS cnt
        FROM all_dates d
        LEFT JOIN (
            SELECT f.id, f.bucket_date, it.cat, it.score
            FROM facts_cte f
            CROSS JOIN LATERAL jsonb_to_recordset(f.payload -> 'items') it(cat text, sub text, pol text, score float8)
        ) it ON it.bucket_date = d.bucket_date
        GROUP BY 1, 2
    )
    SELECT 'each' AS src, * FROM arm_each
    UNION ALL
    SELECT 'rec' AS src, * FROM arm_rec
    ORDER BY 1, 2, 3 NULLS FIRST
    $q$,
    false, 2, 0, 0, true
);

-- =========================================================================
-- Shape 2C: EXISTS (SubPlan) over jsonb_to_recordset(payload->'items') LEFT JOIN dim_mappings
-- =========================================================================
-- Non-unique mapping rows for Shape 2C parity (raw_a/raw_s1 maps to both cat_other and cat_a)
INSERT INTO sf_dim_mappings_2c VALUES
    (3, 'raw_a', 'raw_s1', 'cat_other');
VACUUM (FREEZE, ANALYZE) sf_dim_mappings_2c;

SELECT * FROM pg_temp.check_shape(
    '2C_exists_recordset_left_mapping_4k',
    $q$
    SELECT f.entity_id, count(*) AS cnt, round(avg(f.score)::numeric, 6) AS avg_s
    FROM sf_facts f
    WHERE f.deleted_at IS NULL
      AND EXISTS (
          SELECT 1
          FROM jsonb_to_recordset(f.payload -> 'items') AS it(cat text, sub text, pol text, score float8)
          LEFT JOIN sf_dim_mappings_2c dm ON dm.src_cat = it.cat AND dm.src_sub = it.sub
          WHERE (CASE WHEN f.payload ? 'mapped' THEN it.cat ELSE COALESCE(dm.mapped_cat, it.cat) END) = 'cat_a'
            AND it.pol = 'neg'
      )
    GROUP BY 1
    ORDER BY 1
    $q$,
    false, 1, 0, 0, true, false
);

-- Scale check 4k -> 16k: new non-matching granules must be pruned (no REINDEX, incremental part)
INSERT INTO sf_facts
SELECT
    i,
    1 + ((i - 1) / 512),
    DATE '2025-01-01' + ((i * 7) % 360),
    NULL,
    (5.0 + (i % 5))::float8,
    jsonb_build_object('r1', 5.0::float8, 'r2', 4.0::float8),
    jsonb_build_object('items', jsonb_build_array(
        jsonb_build_object('cat', 'raw_b', 'sub', 'raw_s2', 'pol', 'pos', 'score', 8.0::float8)
    ))
FROM generate_series(4097, 16384) i;
VACUUM (FREEZE, ANALYZE) sf_facts;

SELECT * FROM pg_temp.check_shape(
    '2C_exists_recordset_left_mapping_16k',
    $q$
    SELECT f.entity_id, count(*) AS cnt, round(avg(f.score)::numeric, 6) AS avg_s
    FROM sf_facts f
    WHERE f.deleted_at IS NULL
      AND EXISTS (
          SELECT 1
          FROM jsonb_to_recordset(f.payload -> 'items') AS it(cat text, sub text, pol text, score float8)
          LEFT JOIN sf_dim_mappings_2c dm ON dm.src_cat = it.cat AND dm.src_sub = it.sub
          WHERE (CASE WHEN f.payload ? 'mapped' THEN it.cat ELSE COALESCE(dm.mapped_cat, it.cat) END) = 'cat_a'
            AND it.pol = 'neg'
      )
    GROUP BY 1
    ORDER BY 1
    $q$,
    false, 1, 0, 0, true, true
);

-- Explicit non-silent refusal checks for genuinely unsupported 2B / 2C sub-shapes
SELECT '2B_unsupported_cte_refusal' AS check_name,
       bool_or(NOT used AND slug <> '' AND slug <> 'other') AS has_explicit_refusal
FROM sift.explain_why($q$
    WITH facts_cte AS (
        SELECT f.id, f.entity_id, 1.0 / (f.entity_id - 999) AS ratio
        FROM sf_facts f WHERE f.deleted_at IS NULL
    )
    SELECT entity_id, count(*) FROM facts_cte GROUP BY 1
    UNION ALL
    SELECT entity_id, count(*) FROM facts_cte WHERE ratio > 0 GROUP BY 1
$q$);

SELECT '2C_unsupported_exists_refusal' AS check_name,
       bool_or(NOT used AND slug <> '' AND slug <> 'other') AS has_explicit_refusal
FROM sift.explain_why($q$
    SELECT f.entity_id, count(*)
    FROM sf_facts f
    WHERE EXISTS (
        SELECT 1
        FROM jsonb_to_recordset(f.payload -> 'items') AS it(cat text, sub text, pol text, score float8)
        LEFT JOIN sf_dim_mappings_2c dm ON dm.src_cat < it.cat
        WHERE dm.mapped_cat = 'cat_a'
    )
    GROUP BY 1
$q$);

DROP TABLE sf_facts, sf_dim_mappings_2c, sf_dim_mappings, sf_entity_groups, sf_entity_assignments, sf_dim_entities;
