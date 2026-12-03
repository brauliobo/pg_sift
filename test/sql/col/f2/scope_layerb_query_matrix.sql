-- Pillar 3: Complete Layer B scoped summary query matrix + DUAL_EXCL Top-N
-- Covers all 6 Layer B shapes on Format 2.0 (F8 shredded JSONB maps, CAST/date_trunc
-- window predicates, year/day grouping, joined dims output, categorical FILTER clauses
-- on fact dims and joined dims, and DUAL_EXCL Top-N across live inserts/soft-deletes/VACUUM).

\set ON_ERROR_STOP on
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE entities (
    id int PRIMARY KEY
) WITH (autovacuum_enabled = false);

CREATE TABLE dims (
    id int PRIMARY KEY,
    name text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE entity_groups (
    group_id int NOT NULL,
    entity_id int NOT NULL,
    excl_col timestamptz
) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
    id bigint NOT NULL,
    entity_id int NOT NULL,
    dim_id int NOT NULL,
    dim_code text NOT NULL,
    val1 int NOT NULL,
    metrics jsonb NOT NULL,
    event_date timestamptz NOT NULL,
    excl_col timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO entities SELECT g FROM generate_series(1, 30) g;

INSERT INTO dims VALUES
    (1, 'cat_a'),
    (2, 'cat_b'),
    (3, 'cat_c'),
    (4, 'cat_a');

INSERT INTO entity_groups (group_id, entity_id, excl_col)
SELECT
    CASE WHEN g <= 15 THEN 1 ELSE 2 END,
    g,
    CASE WHEN g IN (14, 15) THEN '2025-12-01 00:00:00+00'::timestamptz ELSE NULL END
FROM generate_series(1, 30) g;

INSERT INTO facts (id, entity_id, dim_id, dim_code, val1, metrics, event_date, excl_col)
SELECT
    g AS id,
    ((g - 1) % 30) + 1 AS entity_id,
    ((g - 1) % 4) + 1 AS dim_id,
    (ARRAY['alpha', 'beta', 'gamma'])[((g - 1) % 3) + 1] AS dim_code,
    ((g * 7) % 100) + 1 AS val1,
    jsonb_build_object(
        'k', round(((((g * 13) % 97) + 1) / 10.0)::numeric, 2),
        'm', round(((((g * 5) % 41) + 1) / 4.0)::numeric, 2)
    ) AS metrics,
    '2024-01-01 00:00:00+00'::timestamptz
        + (((g - 1) % 730) || ' days')::interval
        + (((g * 37) % 86400) || ' seconds')::interval AS event_date,
    CASE WHEN g % 19 = 0 THEN '2025-11-15 00:00:00+00'::timestamptz ELSE NULL END AS excl_col
FROM generate_series(1, 6000) g;

CREATE UNIQUE INDEX entity_groups_active_uq
    ON entity_groups (entity_id, group_id)
    WHERE excl_col IS NULL;

CREATE INDEX entity_groups_journal_idx
    ON entity_groups USING sift_col (entity_id, group_id)
    WITH (track_changes = 'ctid')
    WHERE excl_col IS NULL;

CREATE INDEX facts_sift_idx ON facts USING sift_col (
    id, entity_id, dim_id, dim_code, val1, metrics, event_date, excl_col
) WITH (
    key_order = 'entity_id, event_date',
    paths = 'metrics.* float8',
    scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
    track_changes = 'ctid'
);

VACUUM (FREEZE, ANALYZE) entities, dims, entity_groups, facts;

-- Helper: assert EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) hits Layer B with bounded
-- buffers and zero full Layer A heap fallback, AND 0 EXCEPT ALL diff vs PG SeqScan.
CREATE OR REPLACE FUNCTION check_layerb(
    label text,
    q text,
    expect_source text,
    max_bufs int DEFAULT 400
) RETURNS TABLE(
    case_name text,
    layerb_ok boolean,
    bufs_ok boolean,
    no_heap_ok boolean,
    parity_ok boolean,
    nonempty boolean
) LANGUAGE plpgsql AS $$
DECLARE
    j json;
    src text;
    shared_bufs bigint;
    facts_executed int;
    diff_cnt bigint;
    res_cnt bigint;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO j;

    WITH RECURSIVE nodes(n) AS (
        SELECT j->0->'Plan'
        UNION ALL
        SELECT c
        FROM nodes, json_array_elements(COALESCE(n->'Plans', '[]'::json)) c
    )
    SELECT
        max(CASE WHEN n->>'Custom Plan Provider' = 'Sift Scope Summary' THEN n->>'Scope Source' END),
        COALESCE((j->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
            + COALESCE((j->0->'Plan'->>'Shared Read Blocks')::bigint, 0),
        count(*) FILTER (WHERE n->>'Relation Name' = 'facts' AND COALESCE((n->>'Actual Loops')::int, 0) > 0)
    INTO src, shared_bufs, facts_executed
    FROM nodes;

    EXECUTE 'CREATE TEMP TABLE _sift_res ON COMMIT DROP AS ' || q;
    EXECUTE 'SELECT count(*) FROM _sift_res' INTO res_cnt;

    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE _pg_res ON COMMIT DROP AS ' || q;
    RESET sift.enable_agg;

    EXECUTE $d$
        SELECT count(*) FROM (
            (SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _pg_res)
            UNION ALL
            (SELECT * FROM _pg_res EXCEPT ALL SELECT * FROM _sift_res)
        ) t
    $d$ INTO diff_cnt;

    DROP TABLE _sift_res;
    DROP TABLE _pg_res;

    case_name := label;
    layerb_ok := (src = expect_source);
    bufs_ok := (shared_bufs <= max_bufs);
    no_heap_ok := (facts_executed = 0);
    parity_ok := (diff_cnt = 0);
    nonempty := (res_cnt > 0);
    RETURN NEXT;
END;
$$;

-- 1. AVG((metrics->>'k')::numeric) over F8 shredded JSONB map paths
SELECT * FROM check_layerb(
    '1_avg_numeric_f8',
    $q$
    SELECT count(*) AS n,
           round(avg((f.metrics->>'k')::numeric), 6) AS avg_k,
           round(sum((f.metrics->>'m')::numeric), 4) AS sum_m
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
    $q$,
    'Stored summary'
);

-- 2a. CAST range filter: f.event_date::date BETWEEN ...
SELECT * FROM check_layerb(
    '2a_cast_date_between',
    $q$
    SELECT count(*) AS n, sum(f.val1) AS s
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
      AND f.event_date::date BETWEEN '2025-03-01'::date AND '2025-08-31'::date
    $q$,
    'Stored summary'
);

-- 2b. date_trunc('month', f.event_date) >= ...
SELECT * FROM check_layerb(
    '2b_date_trunc_month_ge',
    $q$
    SELECT count(*) AS n, sum(f.val1) AS s
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
      AND date_trunc('month', f.event_date) >= '2025-07-01 00:00:00+00'::timestamptz
    $q$,
    'Stored summary'
);

-- 2c. date_trunc('year', f.event_date) = ...
SELECT * FROM check_layerb(
    '2c_date_trunc_year_eq',
    $q$
    SELECT count(*) AS n, sum(f.val1) AS s
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
      AND date_trunc('year', f.event_date) = '2025-01-01 00:00:00+00'::timestamptz
    $q$,
    'Stored summary'
);

-- 2d. f.event_date::date = ...
SELECT * FROM check_layerb(
    '2d_cast_date_eq',
    $q$
    SELECT count(*) AS n, sum(f.val1) AS s
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
      AND f.event_date::date = '2025-06-15'::date
    $q$,
    'Stored summary'
);

-- 2e. Non-boundary date_trunc('year', ...) = ... -> empty window via Stored summary
SELECT * FROM check_layerb(
    '2e_date_trunc_year_eq_empty',
    $q$
    SELECT count(*) AS n, sum(f.val1) AS s
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
      AND date_trunc('year', f.event_date) = '2025-02-01 00:00:00+00'::timestamptz
    $q$,
    'Stored summary'
);

-- 2f. Non-UTC session_timezone safety check for 2-arg date_trunc on timestamptz
SET TimeZone = 'America/New_York';
SELECT
    (SELECT count(*) FROM (
        (SELECT count(*), sum(f.val1)
         FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id
         WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
           AND date_trunc('month', f.event_date) >= '2025-07-01 00:00:00-04'::timestamptz
         EXCEPT ALL
         SELECT count(*), sum(f.val1)
         FROM (SELECT * FROM facts OFFSET 0) f JOIN entity_groups eg ON eg.entity_id = f.entity_id
         WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
           AND date_trunc('month', f.event_date) >= '2025-07-01 00:00:00-04'::timestamptz)
    ) d) = 0 AS non_utc_month_parity_ok,
    (SELECT count(*) FROM (
        (SELECT count(*), sum(f.val1)
         FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id
         WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
           AND date_trunc('year', f.event_date) = '2025-01-01 00:00:00-05'::timestamptz
         EXCEPT ALL
         SELECT count(*), sum(f.val1)
         FROM (SELECT * FROM facts OFFSET 0) f JOIN entity_groups eg ON eg.entity_id = f.entity_id
         WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
           AND date_trunc('year', f.event_date) = '2025-01-01 00:00:00-05'::timestamptz)
    ) d) = 0 AS non_utc_year_parity_ok;
SET TimeZone = 'UTC';

-- 3a. GROUP BY date_trunc('year', f.event_date)
SELECT * FROM check_layerb(
    '3a_group_by_year',
    $q$
    SELECT date_trunc('year', f.event_date) AS yr,
           count(*) AS n,
           sum(f.val1) AS s,
           round(avg((f.metrics->>'k')::numeric), 6) AS avg_k
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
    GROUP BY 1
    ORDER BY 1
    $q$,
    'Stored summary'
);

-- 3b. GROUP BY date_trunc('day', f.event_date)
SELECT * FROM check_layerb(
    '3b_group_by_day',
    $q$
    SELECT date_trunc('day', f.event_date) AS dy,
           count(*) AS n,
           sum(f.val1) AS s
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
      AND f.event_date::date BETWEEN '2025-06-01'::date AND '2025-06-15'::date
    GROUP BY 1
    ORDER BY 1
    $q$,
    'Stored summary'
);

-- 4. JOIN dims d ON d.id = f.dim_id with d.name in SELECT + GROUP BY
SELECT * FROM check_layerb(
    '4_join_dims_group_by_name',
    $q$
    SELECT d.name,
           count(*) AS n,
           sum(f.val1) AS s,
           round(avg((f.metrics->>'k')::numeric), 6) AS avg_k
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    JOIN dims d ON d.id = f.dim_id
    WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
    GROUP BY d.name
    ORDER BY d.name
    $q$,
    'Stored summary'
);

-- 5a. Categorical dimension FILTER (WHERE f.dim_code = 'alpha')
SELECT * FROM check_layerb(
    '5a_filter_dim_code',
    $q$
    SELECT count(*) FILTER (WHERE f.dim_code = 'alpha') AS n_alpha,
           sum(f.val1) FILTER (WHERE f.dim_code = 'beta') AS s_beta,
           round(avg((f.metrics->>'k')::numeric) FILTER (WHERE f.dim_code = 'gamma'), 6) AS avg_gamma
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
    $q$,
    'Stored summary'
);

-- 5b. Joined categorical dimension FILTER (WHERE d.name = 'cat_a')
SELECT * FROM check_layerb(
    '5b_filter_joined_dim_name',
    $q$
    SELECT count(*) FILTER (WHERE d.name = 'cat_a') AS n_a,
           sum(f.val1) FILTER (WHERE d.name = 'cat_b') AS s_b,
           round(avg((f.metrics->>'k')::numeric) FILTER (WHERE d.name = 'cat_c'), 6) AS avg_c
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    JOIN dims d ON d.id = f.dim_id
    WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
    $q$,
    'Stored summary'
);

-- 5c. Combined GROUP BY d.name + FILTER (WHERE d.name = ...) + FILTER (WHERE f.dim_code = ...)
SELECT * FROM check_layerb(
    '5c_group_and_filter_dims_combined',
    $q$
    SELECT d.name,
           count(*) AS n_all,
           count(*) FILTER (WHERE d.name = 'cat_a') AS n_a,
           sum(f.val1) FILTER (WHERE f.dim_code = 'alpha') AS s_alpha
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    JOIN dims d ON d.id = f.dim_id
    WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
    GROUP BY d.name
    ORDER BY d.name
    $q$,
    'Stored summary'
);

-- 6a. Top-N under DUAL_EXCL (baseline after initial VACUUM)
SELECT * FROM check_layerb(
    '6a_topn_dual_excl_baseline',
    $q$
    SELECT f.id, f.entity_id, f.event_date, f.val1
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
    ORDER BY f.event_date DESC, f.id DESC
    LIMIT 10
    $q$,
    'Stored Top-N'
);

-- 6b. Live inserts + soft-deletes on BOTH facts and entity_groups (before VACUUM)
INSERT INTO facts (id, entity_id, dim_id, dim_code, val1, metrics, event_date, excl_col)
SELECT
    7000 + g,
    ((g - 1) % 12) + 1,
    ((g - 1) % 4) + 1,
    'alpha',
    200 + g,
    jsonb_build_object('k', 9.5, 'm', 4.25),
    '2026-02-01 00:00:00+00'::timestamptz + (g || ' hours')::interval,
    NULL
FROM generate_series(1, 20) g;

UPDATE facts
SET excl_col = '2026-02-10 00:00:00+00'::timestamptz
WHERE id IN (7020, 7018, 7015, 7012);

UPDATE entity_groups
SET excl_col = '2026-02-10 00:00:00+00'::timestamptz
WHERE group_id = 1 AND entity_id IN (3, 7);

SELECT * FROM check_layerb(
    '6b_topn_dual_excl_live_dml',
    $q$
    SELECT f.id, f.entity_id, f.event_date, f.val1
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
    ORDER BY f.event_date DESC, f.id DESC
    LIMIT 10
    $q$,
    'Stored Top-N'
);

-- 6c. Top-N under DUAL_EXCL after VACUUM (plus Layer B summary parity after live DML + VACUUM)
VACUUM ANALYZE facts, entity_groups;

SELECT * FROM check_layerb(
    '6c_topn_dual_excl_after_vacuum',
    $q$
    SELECT f.id, f.entity_id, f.event_date, f.val1
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
    ORDER BY f.event_date DESC, f.id DESC
    LIMIT 10
    $q$,
    'Stored Top-N'
);

SELECT * FROM check_layerb(
    '6d_summary_after_dml_vacuum',
    $q$
    SELECT d.name,
           count(*) FILTER (WHERE d.name = 'cat_a') AS n_a,
           round(avg((f.metrics->>'k')::numeric), 6) AS avg_k
    FROM facts f
    JOIN entity_groups eg ON eg.entity_id = f.entity_id
    JOIN dims d ON d.id = f.dim_id
    WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL
    GROUP BY d.name
    ORDER BY d.name
    $q$,
    'Stored summary'
);

DROP FUNCTION check_layerb(text, text, text, int);
DROP TABLE facts, entity_groups, dims, entities CASCADE;
DROP EXTENSION pg_sift;
