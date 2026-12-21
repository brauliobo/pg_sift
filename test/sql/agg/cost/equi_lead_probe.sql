-- Synthetic regression test for Finding 03:
-- plan_cached_probe_run_cost (src/agg/cost/read.c:436) passes post-filter
-- Min(inner->plan_rows, scan->plan_rows) and per_row_qual = 0 to cached_probe_cost()
-- when repricing a parameterized B-tree IndexScan or BitmapHeapScan with a selective
-- heap Filter (e.g. a non-indexed date-range filter on a single-column entity_id B-tree).
-- When effective_cache_size >= relpages, sift_agg_cold_share(pages) is 0, so raw_cost
-- is completely zeroed out and the probe is priced only for the ~1% of tuples surviving
-- scan->qual instead of the 100% fetched from the index and heap. Combined with
-- unnest fanout scaling, sift_agg_plan_equiv_cost() rejects Sift Aggregate on [cost]
-- even when scan_cost << normal_cost (7.8x cheaper in PG cost, 62x fewer buffer hits).
--
-- Asserts:
--   1. Exact parity vs sift-off.
--   2. EXPLAIN (ANALYZE, BUFFERS, SIFT) chooses Custom Scan (Sift Aggregate) on both
--      BitmapHeapScan (default) and IndexScan (enable_bitmapscan=off) B-tree probe shapes.
--
-- Fails today: both cases refuse Sift Aggregate on [cost] despite scan_cost (~2,529) << normal_cost (~19,781).

SET sift.test_create_format1 = off;
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '256MB';
SET effective_cache_size = '4GB';
SET sift.explain_refusals = on;
-- Keep plain PG on the B-tree probe (matching larger multi-segment tables where B-tree beats sift_col scan).
SET sift.enable_col_scan = off;

DROP TABLE IF EXISTS maps, ents, facts CASCADE;

CREATE TABLE ents (
    id      int PRIMARY KEY,
    region  text NOT NULL,
    label   text NOT NULL
);

CREATE TABLE maps (
    src_id  int NOT NULL,
    src_key text NOT NULL,
    out_k1  text NOT NULL,
    out_k2  text
);

CREATE TABLE facts (
    id          int NOT NULL,
    entity_id   int NOT NULL,
    src_id      int NOT NULL,
    ts          date NOT NULL,
    deleted_at  timestamp,
    doc         jsonb NOT NULL,
    pad         text NOT NULL
);

INSERT INTO ents (id, region, label)
SELECT e, CASE WHEN e <= 15 THEN 'R1' ELSE 'R2' END, 'lbl_' || (e % 5)
FROM generate_series(1, 1000) AS e;

INSERT INTO maps (src_id, src_key, out_k1, out_k2)
SELECT s, k, 'cat_' || left(k, 1), 'sub_' || s
FROM generate_series(1, 4) AS s,
     unnest(ARRAY['a_1','b_1']) AS k;

-- 200,000 facts: 1,000 entities x 200 rows/entity across 10 years, scattered across ~9,524 heap pages.
-- A 1-month date range keeps ~2 rows/entity while facts_entity_id_idx fetches all 200 (~99% filtered out).
INSERT INTO facts (id, entity_id, src_id, ts, deleted_at, doc, pad)
SELECT
    g,
    1 + ((g - 1) % 1000),
    1 + ((g - 1) % 4),
    DATE '2016-01-01' + (((g - 1) / 1000) * 3650 / 200),
    NULL::timestamp,
    jsonb_build_object(
        'a_1', round((5.0 + ((g * 7) % 50) / 10.0)::numeric, 1),
        'b_1', round((5.0 + ((g * 11) % 50) / 10.0)::numeric, 1)
    ),
    repeat('x', 280)
FROM generate_series(1, 200000) AS g; -- 200k facts scatter 200 rows/entity across ~9.5k heap pages so cold-share pricing fires

CREATE INDEX ents_region_idx ON ents (region);
CREATE INDEX facts_entity_id_idx ON facts (entity_id);

SET client_min_messages = warning;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, src_id, ts, deleted_at, doc)
WITH (key_order = 'entity_id, ts', paths = 'doc.* float8', preagg = basic);
RESET client_min_messages;

VACUUM ANALYZE ents, maps, facts;

CREATE OR REPLACE FUNCTION pg_temp.explain_lines(sql_text text)
RETURNS SETOF text LANGUAGE plpgsql AS $$
BEGIN
    IF current_setting('server_version_num')::int >= 180000 THEN
        RETURN QUERY EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT) ' || sql_text;
    ELSE
        RETURN QUERY EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) ' || sql_text;
    END IF;
END;
$$;

CREATE OR REPLACE FUNCTION pg_temp.check_sift_chosen(
    case_name text,
    sql_text  text,
    disable_bitmap boolean
) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    off_rows jsonb;
    on_rows  jsonb;
    plan_txt text;
    why_txt  text;
    diag     text;
BEGIN
    IF disable_bitmap THEN
        SET LOCAL enable_bitmapscan = off;
    ELSE
        SET LOCAL enable_bitmapscan = on;
    END IF;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', sql_text) INTO off_rows;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', sql_text) INTO on_rows;

    IF off_rows IS DISTINCT FROM on_rows THEN
        RAISE EXCEPTION '[%] parity mismatch: off=% on=%', case_name, off_rows, on_rows;
    END IF;

    SELECT string_agg(line, E'\n')
    INTO plan_txt
    FROM pg_temp.explain_lines(sql_text) AS line;

    IF position('Custom Scan (Sift Aggregate)' IN plan_txt) = 0 THEN
        SELECT string_agg(format('arm=%s used=%s slug=%s scan_cost=%s normal_cost=%s',
                                 arm, used, slug, round(scan_cost::numeric, 1), round(normal_cost::numeric, 1)), E'\n')
        INTO why_txt
        FROM sift.explain_why(sql_text);

        SELECT string_agg(l, E'\n')
        INTO diag
        FROM unnest(string_to_array(plan_txt, E'\n')) AS l
        WHERE l ~ '(Bitmap Heap Scan on facts|Index Scan using facts_entity_id_idx|Rows Removed by Filter|Sift Refusal:)';

        RAISE WARNING '[%] FAIL: Sift Aggregate not chosen!%explain_why:%diag:%',
            case_name, E'\n', E'\n' || coalesce(why_txt, '(none)'), E'\n' || coalesce(diag, '(none)');
        RETURN false;
    END IF;

    RAISE NOTICE '[%] PASS: parity ok and Custom Scan (Sift Aggregate) chosen', case_name;
    RETURN true;
END;
$$;

DO $$
DECLARE
    q text := $q$
        WITH e AS MATERIALIZED (
            SELECT id, label
            FROM ents
            WHERE id <= 15
        ),
        f AS NOT MATERIALIZED (
            SELECT facts.id, facts.entity_id, facts.src_id, facts.doc, 'cur'::text AS period
            FROM facts
            JOIN e ON e.id = facts.entity_id
            WHERE facts.deleted_at IS NULL
              AND facts.ts >= DATE '2025-08-15' AND facts.ts <= DATE '2025-09-14'
            UNION ALL
            SELECT facts.id, facts.entity_id, facts.src_id, facts.doc, 'prev'::text AS period
            FROM facts
            JOIN e ON e.id = facts.entity_id
            WHERE facts.deleted_at IS NULL
              AND facts.ts >= DATE '2024-08-15' AND facts.ts <= DATE '2024-09-14'
        )
        SELECT period,
               coalesce(m.out_k1, split_part(r.key, '_', 1)) AS k1,
               m.out_k2 AS k2,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
               count(DISTINCT f.id) AS cnt_id,
               count(DISTINCT f.entity_id) AS cnt_ent,
               count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt,
               count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 < 6.0) AS lo_cnt
        FROM f
        CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
        LEFT JOIN maps m ON m.src_id = f.src_id AND m.src_key = r.key
        GROUP BY 1, 2, 3
        ORDER BY 1, 2, 3
    $q$;
    ok1 boolean;
    ok2 boolean;
BEGIN
    ok1 := pg_temp.check_sift_chosen('btree_bitmap_heap_probe', q, false);
    ok2 := pg_temp.check_sift_chosen('btree_index_scan_probe', q, true);

    IF NOT (ok1 AND ok2) THEN
        RAISE EXCEPTION 'FAIL: Sift Aggregate declined on [cost] despite scan_cost << normal_cost (bitmap=%, indexscan=%)', ok1, ok2;
    END IF;
END;
$$;

DROP TABLE facts, maps, ents;
DROP EXTENSION pg_sift;
