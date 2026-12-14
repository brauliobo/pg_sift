-- Scale-invariant regression test for multi-referenced CTEs, JSONB EXISTS filters,
-- Top-N entity rollups, and multi-group comparisons on Format 2.3 sift_col indexes.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE entities (
    id int PRIMARY KEY,
    kind text NOT NULL,
    label text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO entities
SELECT i, CASE WHEN i % 2 = 0 THEN 'type_a' ELSE 'type_b' END, 'ent_' || i
FROM generate_series(1, 32) i;

CREATE TABLE entity_groups (
    id serial PRIMARY KEY,
    group_id int NOT NULL,
    entity_id int NOT NULL,
    deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entity_groups_active
    ON entity_groups (group_id, entity_id) WHERE deleted_at IS NULL;
INSERT INTO entity_groups (group_id, entity_id)
SELECT 1 + (i % 4), i FROM generate_series(1, 32) i;

CREATE TABLE code_lookup (
    id int PRIMARY KEY,
    entity_kind text NOT NULL,
    src_label text NOT NULL,
    src_sublabel text NOT NULL,
    dst_label text,
    dst_sublabel text
) WITH (autovacuum_enabled = false);
INSERT INTO code_lookup VALUES
    (1, 'type_a', 'raw_a', 'raw_s1', 'lbl_a', 'sub_1'),
    (2, 'type_b', 'raw_a', 'raw_s1', 'lbl_a', 'sub_1'),
    (3, 'type_a', 'raw_b', 'raw_s2', 'lbl_b', 'sub_2'),
    (4, 'type_b', 'raw_b', 'raw_s2', 'lbl_b', 'sub_2');

CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    deleted_at timestamp,
    grade float8,
    scores jsonb,
    payload jsonb,
    CONSTRAINT facts_scores_obj CHECK (jsonb_typeof(scores) = 'object'),
    CONSTRAINT facts_items_arr CHECK (jsonb_typeof(payload -> 'items') = 'array')
) WITH (autovacuum_enabled = false);

-- 4,096 facts (64 granules of 64 rows): entity_id = 1 (rows 1..128) has score 10 and grade 5
INSERT INTO facts
SELECT
    i,
    1 + ((i - 1) / 128),
    DATE '2025-01-01' + ((i * 7) % 360),
    NULL,
    (5.0 + (i % 5))::float8,
    CASE WHEN i <= 128 THEN jsonb_build_object('s1', 10, 's2', 5)
         ELSE jsonb_build_object('s1', 5, 's2', 4) END,
    CASE
        WHEN i <= 128 AND i % 2 = 0 THEN
            jsonb_build_object('mapped', '1', 'items', jsonb_build_array(
                jsonb_build_object('label', 'lbl_a', 'sublabel', 'sub_1', 'grade', 5)
            ))
        WHEN i <= 128 THEN
            jsonb_build_object('items', jsonb_build_array(
                jsonb_build_object('label', 'raw_a', 'sublabel', 'raw_s1', 'grade', 5)
            ))
        ELSE
            jsonb_build_object('items', jsonb_build_array(
                jsonb_build_object('label', 'raw_b', 'sublabel', 'raw_s2', 'grade', 2)
            ))
    END
FROM generate_series(1, 4096) i;

CREATE INDEX facts_btree ON facts (entity_id, event_date);
CREATE INDEX facts_col ON facts USING sift_col
    (id, entity_id, event_date, deleted_at, grade, scores, payload)
WITH (
    key_order = 'entity_id, event_date',
    paths = 'scores.* float8, payload.mapped astext, payload.items[]{label astext, sublabel astext, grade int4}',
    scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)'
);
VACUUM (FREEZE, ANALYZE) entities, entity_groups, code_lookup, facts;

-- Helper: verify Sift pushdown, 0 CTE Scan on base, 0 B-tree/Seq scans on facts,
-- 0 fact heap rereads/checks, optional granule pruning, and exact EXCEPT ALL parity.
CREATE FUNCTION pg_temp.check_pushdown(
    tag text,
    q text,
    min_sift int,
    min_pruned int DEFAULT 0,
    check_zero_heap bool DEFAULT true
) RETURNS TABLE(
    name text,
    plan_ok bool,
    parity_ok bool
) LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    n_sift int;
    n_fact_scans int;
    n_cte_scans int;
    n_pruned int;
    fact_heap_blks int;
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
        count(*) FILTER (WHERE n->>'Custom Plan Provider' IN (
            'Sift Aggregate', 'Sift Two-Level Aggregate', 'Sift Scope Scan', 'Sift Scope Summary'
        ))::int,
        count(*) FILTER (WHERE n->>'Node Type' IN ('Seq Scan', 'Index Scan', 'Index Only Scan', 'Bitmap Heap Scan')
                           AND n->>'Relation Name' = 'facts'
                           AND COALESCE((n->>'Actual Loops')::int, 0) > 0)::int,
        count(*) FILTER (WHERE n->>'Node Type' = 'CTE Scan'
                           AND n->>'CTE Name' = 'base')::int,
        COALESCE(sum(COALESCE((n->'Sift'->'Granules'->>'Pruned By Zone Map')::int, 0)
                   + COALESCE((n->'Sift'->'Granules'->>'Pruned By Skip Index')::int, 0)
                   + COALESCE((n->'Sift'->'Granules'->>'Pruned By Dictionary')::int, 0)), 0)::int,
        COALESCE(sum(COALESCE((n->>'Rows Reread From Heap')::int, 0)
                   + COALESCE((n->>'Rows Checked Against Heap')::int, 0)
                   + COALESCE((n->'Sift'->'Granules'->>'Reread From Heap')::int, 0)
                   + COALESCE((n->'Sift'->'Scope Work'->>'Rows Checked Against Heap')::int, 0)), 0)::int
    INTO n_sift, n_fact_scans, n_cte_scans, n_pruned, fact_heap_blks
    FROM nodes;

    EXECUTE 'CREATE TEMP TABLE _p_on ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE _p_off ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_agg = on;
    SELECT count(*) INTO diff FROM (
        (TABLE _p_on EXCEPT ALL TABLE _p_off)
        UNION ALL
        (TABLE _p_off EXCEPT ALL TABLE _p_on)
    ) x;
    DROP TABLE _p_on, _p_off;

    name := tag;
    parity_ok := (diff = 0);
    plan_ok := (n_sift >= min_sift)
           AND (n_fact_scans = 0)
           AND (n_cte_scans = 0)
           AND (NOT check_zero_heap OR fact_heap_blks = 0)
           AND (n_pruned >= min_pruned);
    IF NOT parity_ok THEN
        RAISE NOTICE '% PARITY FAIL: diff=%', tag, diff;
    END IF;
    IF NOT plan_ok THEN
        RAISE NOTICE '% PLAN FAIL: n_sift=% n_fact_scans=% n_cte_scans=% n_pruned=% fact_heap_blks=%',
            tag, n_sift, n_fact_scans, n_cte_scans, n_pruned, fact_heap_blks;
    END IF;
    RETURN NEXT;
END $$;

-- =========================================================================
-- 4A: Multi-referenced CTE feeding 2 JSONB-unnest arms joined to all_dates
-- =========================================================================
SELECT * FROM pg_temp.check_pushdown(
    '4A_multiref_cte_month_join_entities_lookup',
    $q$
    WITH all_dates AS (
        SELECT d::date AS bucket
        FROM generate_series(DATE '2025-01-01', DATE '2025-12-01', INTERVAL '1 month') d
    ),
    base AS (
        SELECT f.id, f.entity_id, e.kind,
               date_trunc('month', f.event_date::timestamp)::date AS bucket,
               f.scores, f.payload
        FROM facts f
        JOIN entities e ON e.id = f.entity_id
        WHERE f.deleted_at IS NULL
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-12-31'
    ),
    arm_each AS (
        SELECT d.bucket, kv.k AS label, round(avg((kv.v)::float8)::numeric, 6) AS avg_v, count(kv.id) AS cnt
        FROM all_dates d
        LEFT JOIN (
            SELECT b.id, b.bucket, kv.k, kv.v
            FROM base b
            CROSS JOIN LATERAL jsonb_each(b.scores) AS kv(k, v)
        ) kv ON kv.bucket = d.bucket
        GROUP BY 1, 2
    ),
    arm_rec AS (
        SELECT d.bucket, it.label, round(avg(it.grade)::numeric, 6) AS avg_v, count(it.id) AS cnt
        FROM all_dates d
        LEFT JOIN (
            SELECT b.id, b.bucket,
                   CASE WHEN b.payload ? 'mapped' THEN it.label ELSE COALESCE(cl.dst_label, it.label) END AS label,
                   it.grade
            FROM base b
            CROSS JOIN LATERAL jsonb_to_recordset(b.payload -> 'items') AS it(label text, sublabel text, grade int)
            LEFT JOIN code_lookup cl
              ON cl.entity_kind = b.kind AND cl.src_label = it.label AND cl.src_sublabel = it.sublabel
        ) it ON it.bucket = d.bucket
        GROUP BY 1, 2
    )
    SELECT 'each' AS src, * FROM arm_each
    UNION ALL
    SELECT 'rec' AS src, * FROM arm_rec
    ORDER BY 1, 2, 3 NULLS FIRST
    $q$,
    2, 0, true
);

SELECT * FROM pg_temp.check_pushdown(
    '4A_multiref_cte_week_and_quarter',
    $q$
    WITH all_dates AS (
        SELECT d::date AS bucket
        FROM generate_series(DATE '2025-01-01', DATE '2025-12-31', INTERVAL '3 months') d
    ),
    base AS (
        SELECT f.id, f.entity_id,
               date_trunc('quarter', f.event_date::timestamp)::date AS bucket,
               f.scores, f.payload
        FROM facts f
        WHERE f.deleted_at IS NULL
          AND f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-12-31'
    ),
    arm_each AS (
        SELECT d.bucket, kv.k AS label, round(avg((kv.v)::float8)::numeric, 6) AS avg_v, count(kv.id) AS cnt
        FROM all_dates d
        LEFT JOIN (
            SELECT b.id, b.bucket, kv.k, kv.v
            FROM base b
            CROSS JOIN LATERAL jsonb_each(b.scores) AS kv(k, v)
        ) kv ON kv.bucket = d.bucket
        GROUP BY 1, 2
    ),
    arm_rec AS (
        SELECT d.bucket, it.label, round(avg(it.grade)::numeric, 6) AS avg_v, count(it.id) AS cnt
        FROM all_dates d
        LEFT JOIN (
            SELECT b.id, b.bucket, it.label, it.grade
            FROM base b
            CROSS JOIN LATERAL jsonb_to_recordset(b.payload -> 'items') AS it(label text, sublabel text, grade int)
        ) it ON it.bucket = d.bucket
        GROUP BY 1, 2
    )
    SELECT 'each' AS src, * FROM arm_each
    UNION ALL
    SELECT 'rec' AS src, * FROM arm_rec
    ORDER BY 1, 2, 3 NULLS FIRST
    $q$,
    2, 0, true
);

-- =========================================================================
-- 4B: EXISTS (SubPlan) JSONB element filters (4k)
-- =========================================================================
SELECT * FROM pg_temp.check_pushdown(
    '4B_exists_jsonb_each_numeric_4k',
    $q$
    SELECT f.entity_id, count(*) AS cnt, round(avg(f.grade)::numeric, 6) AS avg_g
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND EXISTS (
          SELECT 1 FROM jsonb_each(f.scores) AS kv(k, v)
          WHERE (kv.v)::numeric = 10
      )
    GROUP BY 1
    ORDER BY 1
    $q$,
    1, 50, true
);

SELECT * FROM pg_temp.check_pushdown(
    '4B_exists_recordset_outer_join_lookup_4k',
    $q$
    SELECT f.entity_id, count(*) AS cnt, round(avg(f.grade)::numeric, 6) AS avg_g
    FROM facts f
    JOIN entities e ON e.id = f.entity_id
    WHERE f.deleted_at IS NULL
      AND EXISTS (
          SELECT 1
          FROM jsonb_to_recordset(f.payload -> 'items') AS it(label text, sublabel text, grade int)
          LEFT JOIN code_lookup cl
            ON cl.entity_kind = e.kind AND cl.src_label = it.label AND cl.src_sublabel = it.sublabel
          WHERE (CASE WHEN f.payload ? 'mapped' THEN it.label ELSE COALESCE(cl.dst_label, it.label) END) = 'lbl_a'
            AND it.grade = 5
      )
    GROUP BY 1
    ORDER BY 1
    $q$,
    1, 50, true
);

-- =========================================================================
-- Scale check 4k -> 16k: non-matching granules pruned + Top-N & peer comparison
-- =========================================================================
INSERT INTO facts
SELECT
    i,
    1 + ((i - 1) / 512),
    DATE '2025-01-01' + ((i * 7) % 360),
    NULL,
    (5.0 + (i % 5))::float8,
    jsonb_build_object('s1', 5, 's2', 4),
    jsonb_build_object('items', jsonb_build_array(
        jsonb_build_object('label', 'raw_b', 'sublabel', 'raw_s2', 'grade', 2)
    ))
FROM generate_series(4097, 16384) i;
VACUUM (FREEZE, ANALYZE) facts;

SELECT * FROM pg_temp.check_pushdown(
    '4B_exists_jsonb_each_numeric_16k',
    $q$
    SELECT f.entity_id, count(*) AS cnt, round(avg(f.grade)::numeric, 6) AS avg_g
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND EXISTS (
          SELECT 1 FROM jsonb_each(f.scores) AS kv(k, v)
          WHERE (kv.v)::numeric = 10
      )
    GROUP BY 1
    ORDER BY 1
    $q$,
    1, 240, true
);

SELECT * FROM pg_temp.check_pushdown(
    '4B_exists_recordset_outer_join_lookup_16k',
    $q$
    SELECT f.entity_id, count(*) AS cnt, round(avg(f.grade)::numeric, 6) AS avg_g
    FROM facts f
    JOIN entities e ON e.id = f.entity_id
    WHERE f.deleted_at IS NULL
      AND EXISTS (
          SELECT 1
          FROM jsonb_to_recordset(f.payload -> 'items') AS it(label text, sublabel text, grade int)
          LEFT JOIN code_lookup cl
            ON cl.entity_kind = e.kind AND cl.src_label = it.label AND cl.src_sublabel = it.sublabel
          WHERE (CASE WHEN f.payload ? 'mapped' THEN it.label ELSE COALESCE(cl.dst_label, it.label) END) = 'lbl_a'
            AND it.grade = 5
      )
    GROUP BY 1
    ORDER BY 1
    $q$,
    1, 240, true
);

-- =========================================================================
-- 4C: Top-5 entity rollup & multi-group peer comparison (16k)
-- =========================================================================
SELECT * FROM pg_temp.check_pushdown(
    '4C_top5_entity_rollup_left_join',
    $q$
    SELECT e.id, e.label, count(f.id) AS cnt, round(avg(f.grade)::numeric, 6) AS avg_g
    FROM entities e
    LEFT JOIN facts f ON f.entity_id = e.id AND f.deleted_at IS NULL
    WHERE e.id IN (SELECT entity_id FROM entity_groups WHERE group_id = 1 AND deleted_at IS NULL)
    GROUP BY 1, 2
    ORDER BY count(f.id) DESC, e.id
    LIMIT 5
    $q$,
    1, 0, true
);

SELECT * FROM pg_temp.check_pushdown(
    '4C_peer_group_comparison_union_all',
    $q$
    SELECT 'target' AS grp, count(f.id) AS cnt, round(avg(f.grade)::numeric, 6) AS avg_g
    FROM entities e
    LEFT JOIN facts f ON f.entity_id = e.id AND f.deleted_at IS NULL
    WHERE e.id IN (SELECT entity_id FROM entity_groups WHERE group_id = 1 AND deleted_at IS NULL)
    UNION ALL
    SELECT 'peers' AS grp, count(f.id) AS cnt, round(avg(f.grade)::numeric, 6) AS avg_g
    FROM entities e
    LEFT JOIN facts f ON f.entity_id = e.id AND f.deleted_at IS NULL
    WHERE e.id IN (SELECT entity_id FROM entity_groups WHERE group_id IN (2, 3) AND deleted_at IS NULL)
    ORDER BY 1
    $q$,
    2, 0, true
);

SELECT * FROM pg_temp.check_pushdown(
    '4C_peer_group_comparison_case',
    $q$
    SELECT CASE WHEN f.entity_id IN (SELECT entity_id FROM entity_groups WHERE group_id = 1 AND deleted_at IS NULL)
                THEN 'target' ELSE 'peer' END AS grp,
           count(*) AS cnt, round(avg(f.grade)::numeric, 6) AS avg_g
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.entity_id IN (SELECT entity_id FROM entity_groups WHERE group_id IN (1, 2, 3) AND deleted_at IS NULL)
    GROUP BY 1
    ORDER BY 1
    $q$,
    1, 0, true
);

-- Edge-case numeric rounding parity for jsonb_each((kv.v)::numeric = 10):
-- 10.0000000000000001 rounds to 10.0 in float8 and must NOT match = 10.
INSERT INTO facts VALUES (
    16385, 2, DATE '2025-06-01', NULL, 5.0,
    '{"s1": 10.0000000000000001, "s2": 9.9999999999999999}'::jsonb,
    '{"items": [{"label": "raw_b", "sublabel": "raw_s2", "grade": 2}]}'::jsonb
);
VACUUM (FREEZE, ANALYZE) facts;

SELECT * FROM pg_temp.check_pushdown(
    '4B_exists_jsonb_each_numeric_rounding_parity',
    $q$
    SELECT f.entity_id, count(*) AS cnt
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND EXISTS (
          SELECT 1 FROM jsonb_each(f.scores) AS kv(k, v)
          WHERE (kv.v)::numeric = 10
      )
    GROUP BY 1
    ORDER BY 1
    $q$,
    1, 240, false
);

DROP TABLE facts, code_lookup, entity_groups, entities;
