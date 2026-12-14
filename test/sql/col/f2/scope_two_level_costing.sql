-- Regression test for planner [cost] refusals across arm: scope, arm: two_level, and arm: single
-- (with competing B-tree (entity_id, event_date) index and sift_preagg derived_shape fallback).
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET TimeZone = 'UTC';
SET random_page_cost = 1.1;

CREATE TABLE dim_entities (
    id int PRIMARY KEY,
    kind text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO dim_entities SELECT g, 't' || (g % 4) FROM generate_series(1, 32) g;

CREATE TABLE entity_groups (
    id serial PRIMARY KEY,
    group_id int NOT NULL,
    entity_id int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entity_groups_active ON entity_groups (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO entity_groups (group_id, entity_id)
SELECT 1 + (e - 1) / 8, e FROM generate_series(1, 32) e;

CREATE TABLE entity_assignments (
    id serial PRIMARY KEY,
    sub_id int NOT NULL,
    entity_id int,
    group_id int,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entity_assignments_direct ON entity_assignments (entity_id, sub_id)
    WHERE deleted_at IS NULL AND entity_id IS NOT NULL;
CREATE UNIQUE INDEX entity_assignments_group ON entity_assignments (group_id, sub_id)
    WHERE deleted_at IS NULL AND group_id IS NOT NULL;
INSERT INTO entity_assignments (sub_id, entity_id, group_id) VALUES
    (1, 1, NULL),
    (1, NULL, 1),
    (1, NULL, 2),
    (2, NULL, 3),
    (2, NULL, 4);

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    lang text NOT NULL,
    composition text NOT NULL,
    score float8 NOT NULL,
    metrics jsonb NOT NULL,
    doc jsonb NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
    g,
    1 + ((g - 1) % 32),
    DATE '2025-01-01' + ((g * 7) % 365),
    (ARRAY['en', 'es', 'fr', 'de', 'pt'])[1 + (g % 5)],
    (ARRAY['solo', 'couple', 'family', 'business'])[1 + ((g / 5) % 4)],
    round((5.0 + (g % 51) * 0.1)::numeric, 1)::float8,
    jsonb_build_object(
        'overall', round((5.0 + (g % 51) * 0.1)::numeric, 1),
        'service', round((4.0 + ((g * 3) % 61) * 0.1)::numeric, 1)
    ),
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('cat', 'c' || (g % 3), 'val', round((5.0 + (g % 51) * 0.1)::numeric, 1)),
            jsonb_build_object('cat', 'c' || ((g + 1) % 3), 'val', round((4.0 + ((g * 3) % 61) * 0.1)::numeric, 1))
        )
    ),
    CASE WHEN g % 100 = 0 THEN TIMESTAMPTZ '2026-01-01 00:00:00Z' END
FROM generate_series(1, 8192) g;

VACUUM (FREEZE, ANALYZE) facts, dim_entities, entity_groups, entity_assignments;

CREATE INDEX facts_bt_entity_date ON facts (entity_id, event_date);
CREATE INDEX facts_col ON facts USING sift_col (entity_id, event_date, id, lang, composition, score, metrics, doc, deleted_at)
    WITH (key_order = 'entity_id, event_date', track_changes = 'ctid',
          paths = 'metrics.* float8, doc.items[]{cat astext, val float8}', preagg = 'basic');
CREATE INDEX facts_preagg ON facts USING sift_preagg (entity_id, event_date) INCLUDE (score)
    WITH (base = 'facts_col', measures = 'count(*), sum(score)', granularity = 'granule', refresh = 'vacuum')
    WHERE deleted_at IS NULL;
CREATE INDEX facts_scope_group ON facts USING sift_scope (entity_id, event_date)
    WITH (base = 'facts_col', pairs = 'entity_groups(entity_id, group_id) using entity_groups_active',
          dims = 'lang, composition', measures = 'metrics.*: [6, 8], doc.items[].val: [6, 8]', refresh = 'vacuum')
    WHERE deleted_at IS NULL;
CREATE INDEX facts_scope_sub ON facts USING sift_scope (entity_id, event_date)
    WITH (base = 'facts_col',
          pairs = 'entity_assignments(entity_id, sub_id) using entity_assignments_direct | entity_assignments(group_id, sub_id) using entity_assignments_group via entity_groups(group_id, entity_id) using entity_groups_active',
          dims = 'lang, composition', measures = 'metrics.*: [6, 8], doc.items[].val: [6, 8]', refresh = 'vacuum')
    WHERE deleted_at IS NULL;

VACUUM (FREEZE, ANALYZE) facts;

CREATE FUNCTION pg_temp.check_shape(
    label text,
    q text,
    expect_provider text,
    OUT shape text,
    OUT provider_ok bool,
    OUT no_btree_fallback bool,
    OUT no_cost_refusal bool,
    OUT heap_reads_ok bool,
    OUT parity_ok bool
) LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    line text;
    has_cost_refusal bool := false;
    h0 bigint;
    h1 bigint;
    sift_heap bigint;
    pg_heap bigint;
    diff_cnt bigint;
BEGIN
    shape := label;
    PERFORM set_config('sift.explain_refusals', 'on', true);
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS ON, TIMING OFF, FORMAT JSON) ' || q INTO j;
    provider_ok := jsonb_path_exists(
        j,
        format('strict $.** ? (@."Custom Plan Provider" == "%s" && @."Actual Loops" > 0)', expect_provider)::jsonpath
    );
    no_btree_fallback := NOT jsonb_path_exists(
        j,
        'strict $.** ? (@."Index Name" == "facts_bt_entity_date" && @."Actual Loops" > 0)'
    );
    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR line IN EXECUTE 'EXPLAIN (COSTS OFF, SIFT) ' || q LOOP
            IF line LIKE '%Sift Refusal:%[cost]%' AND expect_provider <> 'Sift Scope Summary' THEN
                has_cost_refusal := true;
            END IF;
            IF line LIKE '%Sift Refusal:%scope%[cost]%' OR line LIKE '%Sift Refusal:%two_level%[cost]%' THEN
                has_cost_refusal := true;
            END IF;
        END LOOP;
    ELSE
        SELECT EXISTS (
            SELECT 1 FROM sift.explain_why(q)
            WHERE NOT used AND slug = 'cost'
              AND (expect_provider <> 'Sift Scope Summary' OR arm IN ('scope', 'two_level'))
        ) INTO has_cost_refusal;
    END IF;
    no_cost_refusal := NOT has_cost_refusal;
    PERFORM set_config('sift.explain_refusals', 'off', true);

    -- Measure fact-heap buffer reads under Sift vs PG fallback
    h0 := pg_stat_get_xact_blocks_fetched('facts'::regclass);
    EXECUTE 'CREATE TEMP TABLE _sift_res ON COMMIT DROP AS ' || q;
    h1 := pg_stat_get_xact_blocks_fetched('facts'::regclass);
    sift_heap := h1 - h0;

    PERFORM set_config('sift.enable_agg', 'off', true);
    h0 := pg_stat_get_xact_blocks_fetched('facts'::regclass);
    EXECUTE 'CREATE TEMP TABLE _pg_res ON COMMIT DROP AS ' || q;
    h1 := pg_stat_get_xact_blocks_fetched('facts'::regclass);
    pg_heap := h1 - h0;
    PERFORM set_config('sift.enable_agg', 'on', true);

    heap_reads_ok := (sift_heap = 0) OR (pg_heap > 0 AND sift_heap * 20 <= pg_heap);

    SELECT count(*) INTO diff_cnt FROM (
        (TABLE _sift_res EXCEPT ALL TABLE _pg_res)
        UNION ALL
        (TABLE _pg_res EXCEPT ALL TABLE _sift_res)
    ) d;
    parity_ok := (diff_cnt = 0);

    DROP TABLE _sift_res, _pg_res;
END $$;

-- Warm relcache / F2 plan cache with one statement before costing checks
SELECT count(*) > 0 AS warmed FROM facts WHERE deleted_at IS NULL;

-- Gate 1, 2, 3 across all typified production shapes
SELECT * FROM pg_temp.check_shape(
    'a1_2hop_sub_overall',
    $q$
    SELECT count(*), round(avg((f.metrics->>'overall')::float8)::numeric, 6)
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-02-01'
      AND f.entity_id IN (
          SELECT a.entity_id FROM entity_assignments a
          WHERE a.sub_id = 1 AND a.deleted_at IS NULL AND a.entity_id IS NOT NULL
          UNION
          SELECT eg.entity_id FROM entity_assignments a
          JOIN entity_groups eg ON eg.group_id = a.group_id
          WHERE a.sub_id = 1 AND a.deleted_at IS NULL AND a.group_id IS NOT NULL AND eg.deleted_at IS NULL
      )
    $q$,
    'Sift Scope Summary'
);

SELECT * FROM pg_temp.check_shape(
    'a2_2hop_sub_two_level_overall',
    $q$
    SELECT count(*), round(avg(val)::numeric, 6)
    FROM (
        SELECT f.id, avg(it.val) AS val
        FROM facts f
        CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(cat text, val float8)
        WHERE f.deleted_at IS NULL AND it.val IS NOT NULL
          AND f.lang = 'en'
          AND f.composition = 'solo'
          AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-01-15'
          AND f.entity_id IN (
              SELECT a.entity_id FROM entity_assignments a
              WHERE a.sub_id = 1 AND a.deleted_at IS NULL AND a.entity_id IS NOT NULL
              UNION
              SELECT eg.entity_id FROM entity_assignments a
              JOIN entity_groups eg ON eg.group_id = a.group_id
              WHERE a.sub_id = 1 AND a.deleted_at IS NULL AND a.group_id IS NOT NULL AND eg.deleted_at IS NULL
          )
        GROUP BY f.id
    ) s
    $q$,
    'Sift Two-Level Aggregate'
);

SELECT * FROM pg_temp.check_shape(
    'b1_multigroup_per_month_scope',
    $q$
    SELECT eg.group_id, date_trunc('month', f.event_date)::date AS m,
           count(*), round(avg((f.metrics->>'overall')::float8)::numeric, 6)
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id AND eg.deleted_at IS NULL
    WHERE f.deleted_at IS NULL
      AND eg.group_id IN (1, 2)
      AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
    GROUP BY 1, 2
    $q$,
    'Sift Scope Summary'
);

SELECT * FROM pg_temp.check_shape(
    'b2_multigroup_per_month_two_level',
    $q$
    SELECT group_id, date_trunc('month', event_date)::date AS m,
           count(*), round(avg(val)::numeric, 6)
    FROM (
        SELECT f.id, eg.group_id, f.event_date, avg(it.val) AS val
        FROM facts f
        JOIN entity_groups eg ON eg.entity_id = f.entity_id AND eg.deleted_at IS NULL
        CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(cat text, val float8)
        WHERE f.deleted_at IS NULL AND it.val IS NOT NULL
          AND eg.group_id IN (1, 2)
          AND f.lang = 'en'
          AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-02-01'
        GROUP BY f.id, eg.group_id, f.event_date
    ) s
    GROUP BY 1, 2
    $q$,
    'Sift Two-Level Aggregate'
);

SELECT * FROM pg_temp.check_shape(
    'c_competitor_scalar_filter_single',
    $q$
    SELECT f.entity_id, count(*), round(avg((f.metrics->>'overall')::float8)::numeric, 6)
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id AND eg.deleted_at IS NULL
    WHERE f.deleted_at IS NULL
      AND eg.group_id = 1
      AND f.lang = 'en'
      AND f.composition = 'solo'
      AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-01-15'
    GROUP BY 1
    $q$,
    'Sift Aggregate'
);

SELECT * FROM pg_temp.check_shape(
    'd1_periodic_per_month_two_level',
    $q$
    SELECT date_trunc('month', event_date)::date AS m,
           count(*), round(avg(val)::numeric, 6)
    FROM (
        SELECT f.id, f.event_date, avg(m.value::float8) AS val
        FROM facts f, jsonb_each_text(f.metrics) m
        WHERE f.deleted_at IS NULL
          AND f.entity_id = 1
          AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-02-01'
        GROUP BY f.id, f.event_date
    ) s
    GROUP BY 1
    $q$,
    'Sift Two-Level Aggregate'
);

SELECT * FROM pg_temp.check_shape(
    'd2_top_entities_5_two_level',
    $q$
    SELECT entity_id, count(*), round(avg(val)::numeric, 6)
    FROM (
        SELECT f.id, f.entity_id, avg(it.val) AS val
        FROM facts f
        JOIN entity_groups eg ON eg.entity_id = f.entity_id AND eg.deleted_at IS NULL
        CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS it(cat text, val float8)
        WHERE f.deleted_at IS NULL AND it.val IS NOT NULL
          AND eg.group_id = 1
          AND f.lang = 'en'
          AND f.composition = 'solo'
          AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-02-01'
        GROUP BY f.id, f.entity_id
    ) s
    GROUP BY 1
    ORDER BY 2 DESC, 1
    LIMIT 5
    $q$,
    'Sift Two-Level Aggregate'
);

-- Guardrail: tiny 1-row PK probe must still use native PostgreSQL Index Scan
CREATE FUNCTION pg_temp.is_pk_index_scan(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
    RETURN jsonb_path_exists(j, 'strict $.** ? (@."Index Name" == "facts_pkey")')
       AND NOT jsonb_path_exists(j, 'strict $.** ? (@."Custom Plan Provider" != null)');
END $$;

SELECT pg_temp.is_pk_index_scan('SELECT count(*), avg(score) FROM facts WHERE id = 42') AS tiny_pk_stays_pg;

-- Gate 2 (scaling): scaling facts 4k -> 16k keeps scope-answered overall buffer reads <= 1.25x
CREATE FUNCTION pg_temp.scope_total_buffers(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO j;
    RETURN coalesce((j->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
         + coalesce((j->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
END $$;

CREATE TABLE facts_scale (LIKE facts INCLUDING DEFAULTS INCLUDING CONSTRAINTS) WITH (autovacuum_enabled = false);
INSERT INTO facts_scale SELECT * FROM facts WHERE id <= 4096;
VACUUM (FREEZE, ANALYZE) facts_scale;
CREATE INDEX facts_scale_bt ON facts_scale (entity_id, event_date);
CREATE INDEX facts_scale_col ON facts_scale USING sift_col (entity_id, event_date, id, lang, composition, score, metrics, doc, deleted_at)
    WITH (key_order = 'entity_id, event_date', track_changes = 'ctid',
          paths = 'metrics.* float8, doc.items[]{cat astext, val float8}', preagg = 'basic');
CREATE INDEX facts_scale_scope_sub ON facts_scale USING sift_scope (entity_id, event_date)
    WITH (base = 'facts_scale_col',
          pairs = 'entity_assignments(entity_id, sub_id) using entity_assignments_direct | entity_assignments(group_id, sub_id) using entity_assignments_group via entity_groups(group_id, entity_id) using entity_groups_active',
          dims = 'lang, composition', measures = 'metrics.*: [6, 8], doc.items[].val: [6, 8]', refresh = 'vacuum')
    WHERE deleted_at IS NULL;
VACUUM (FREEZE, ANALYZE) facts_scale;

SELECT pg_temp.scope_total_buffers($q$
    SELECT count(*), avg((f.metrics->>'overall')::float8)
    FROM facts_scale f
    WHERE f.deleted_at IS NULL
      AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
      AND f.entity_id IN (
          SELECT a.entity_id FROM entity_assignments a
          WHERE a.sub_id = 1 AND a.deleted_at IS NULL AND a.entity_id IS NOT NULL
          UNION
          SELECT eg.entity_id FROM entity_assignments a
          JOIN entity_groups eg ON eg.group_id = a.group_id
          WHERE a.sub_id = 1 AND a.deleted_at IS NULL AND a.group_id IS NOT NULL AND eg.deleted_at IS NULL
      )
$q$) AS bufs_4k \gset

INSERT INTO facts_scale
SELECT
    g,
    1 + ((g - 1) % 32),
    DATE '2025-01-01' + ((g * 7) % 365),
    (ARRAY['en', 'es', 'fr', 'de', 'pt'])[1 + (g % 5)],
    (ARRAY['solo', 'couple', 'family', 'business'])[1 + ((g / 5) % 4)],
    round((5.0 + (g % 51) * 0.1)::numeric, 1)::float8,
    jsonb_build_object(
        'overall', round((5.0 + (g % 51) * 0.1)::numeric, 1),
        'service', round((4.0 + ((g * 3) % 61) * 0.1)::numeric, 1)
    ),
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('cat', 'c' || (g % 3), 'val', round((5.0 + (g % 51) * 0.1)::numeric, 1)),
            jsonb_build_object('cat', 'c' || ((g + 1) % 3), 'val', round((4.0 + ((g * 3) % 61) * 0.1)::numeric, 1))
        )
    ),
    CASE WHEN g % 100 = 0 THEN TIMESTAMPTZ '2026-01-01 00:00:00Z' END
FROM generate_series(4097, 16384) g;
VACUUM (FREEZE, ANALYZE) facts_scale;

SELECT pg_temp.scope_total_buffers($q$
    SELECT count(*), avg((f.metrics->>'overall')::float8)
    FROM facts_scale f
    WHERE f.deleted_at IS NULL
      AND f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01'
      AND f.entity_id IN (
          SELECT a.entity_id FROM entity_assignments a
          WHERE a.sub_id = 1 AND a.deleted_at IS NULL AND a.entity_id IS NOT NULL
          UNION
          SELECT eg.entity_id FROM entity_assignments a
          JOIN entity_groups eg ON eg.group_id = a.group_id
          WHERE a.sub_id = 1 AND a.deleted_at IS NULL AND a.group_id IS NOT NULL AND eg.deleted_at IS NULL
      )
$q$) AS bufs_16k \gset

SELECT (:bufs_4k > 0 AND :bufs_16k * 4 <= :bufs_4k * 5) AS scale_4k_to_16k_within_1_25x;

DROP TABLE facts_scale, facts, entity_assignments, entity_groups, dim_entities;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
