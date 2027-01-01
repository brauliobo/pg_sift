-- Fact-level shredded JSONB scalar paths (doc2.k) as sift_preagg dimensions
-- alongside unnest (map, list, and list_lookup), including CASE IN (SELECT ...),
-- two-level per-fact rollups, live-delta parity, incremental refresh, and sift.check.
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE SCHEMA preagg_fact_jsonb_dim_unnest;
SET search_path = preagg_fact_jsonb_dim_unnest, public;

CREATE TABLE codes (code text PRIMARY KEY);
INSERT INTO codes (code) VALUES ('v1'), ('v2');

CREATE TABLE ents (id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO ents (id, kind)
SELECT g, 'c' || (g % 2) FROM generate_series(1, 20) AS g;
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);

CREATE TABLE maps (
    id int PRIMARY KEY, kind text NOT NULL, k1 text NOT NULL, k2 text NOT NULL,
    out_k1 text, out_k2 text, scopes int[]
);
INSERT INTO maps (id, kind, k1, k2, out_k1, out_k2, scopes)
SELECT row_number() OVER (), 'c' || k, 'a' || a, 'b' || b, 'ok1_' || a, 'ok2_' || b, '{}'::int[]
FROM generate_series(0, 1) AS k, generate_series(1, 3) AS a, generate_series(1, 3) AS b;
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

CREATE TABLE facts (
    id int PRIMARY KEY, ent_id int NOT NULL, dt date NOT NULL, doc1 jsonb NOT NULL, doc2 jsonb NOT NULL
);

INSERT INTO facts (id, ent_id, dt, doc1, doc2)
SELECT g, 1 + (g % 20), DATE '2025-01-01' + ((g * 7) % 365),
       jsonb_build_object(
           'm1', round((4.0 + (g % 7))::numeric, 1),
           'm2', round((3.0 + ((g * 3) % 8))::numeric, 1),
           'm3', round((5.0 + ((g * 5) % 6))::numeric, 1)
       ),
       (CASE WHEN g % 5 = 0 THEN '{}'::jsonb ELSE jsonb_build_object('k', 'v' || (1 + (g % 4))) END) ||
       (CASE WHEN g % 512 = 0 THEN '{"fixed":true}'::jsonb ELSE '{}'::jsonb END) ||
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'a' || (1 + (g % 3)), 'k2', 'b' || (1 + (g % 3)),
                                  'tag', 't' || (1 + (g % 3)), 'val', (1 + (g % 10))::float8),
               jsonb_build_object('k1', 'a' || (1 + ((g + 1) % 3)), 'k2', 'b' || (1 + ((g + 2) % 3)),
                                  'tag', 't' || (1 + ((g + 1) % 3)), 'val', (1 + ((g + 3) % 10))::float8)
           )
       )
FROM generate_series(1, 16000) AS g;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, doc1, doc2)
WITH (
    key_order = 'ent_id, dt',
    paths = 'doc1.* float8, doc2.k astext, doc2.fixed astext, doc2.items[]{k1 astext, k2 astext, tag astext, val float8}',
    preagg = 'off'
);

-- Negative DDL checks
\set ON_ERROR_STOP off
CREATE INDEX bad_missing_dim ON facts USING sift_preagg (ent_id, dt)
WITH (base = 'col_idx', unnest = 'doc1.*', dims = 'doc2.missing', measures = 'avg(value)');

CREATE INDEX bad_no_elem_dim_or_meas ON facts USING sift_preagg (ent_id, dt)
WITH (base = 'col_idx', unnest = 'doc2.items', dims = 'doc2.k');
\set ON_ERROR_STOP on

-- Case A: Map unnest with fact-level shredded dim doc2.k
CREATE INDEX preagg_map ON facts USING sift_preagg (ent_id, dt)
WITH (
    base = 'col_idx',
    unnest = 'doc1.*',
    dims = 'doc2.k',
    measures = 'avg(value), count(distinct id), buckets(value, 6.0, 8.0), per_fact',
    granularity = 'granule'
);

-- Case B: List unnest + per_fact rollups with fact-level shredded dim doc2.k
CREATE INDEX preagg_list ON facts USING sift_preagg (ent_id, dt)
WITH (
    base = 'col_idx',
    unnest = 'doc2.items',
    dims = 'k1, k2, doc2.k',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = 'tag',
    granularity = 'granule'
);

-- Case C: List unnest + list_lookup + per_fact rollups with fact-level shredded dim doc2.k
CREATE INDEX preagg_list_lookup ON facts USING sift_preagg (ent_id, dt)
WITH (
    base = 'col_idx',
    unnest = 'doc2.items',
    dims = 'out_k1, out_k2, doc2.k',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = 'tag',
    list_lookup = 'ent_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scopes, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc2.fixed',
    granularity = 'granule'
);

ANALYZE codes, ents, maps, facts;

SELECT 'check_initial',
       (SELECT count(*) FROM sift.check('preagg_map', true)) AS map_err,
       (SELECT count(*) FROM sift.check('preagg_list', true)) AS list_err,
       (SELECT count(*) FROM sift.check('preagg_list_lookup', true)) AS ll_err;

CREATE FUNCTION pg_temp.verify_query(p_case text, p_sql text, p_expect_idx text, p_two_level boolean, p_require_zero boolean DEFAULT true)
RETURNS TABLE(case_id text, ok boolean, zero_scan boolean, stored boolean, diffs int)
LANGUAGE plpgsql AS $$
DECLARE
    j          jsonb;
    p          jsonb;
    has_idx    boolean;
    zscan      boolean;
    has_stored boolean;
    diff_cnt   int;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || p_sql INTO j;
    p := j->0->'Plan';

    IF p_two_level THEN
        has_idx := true;
        zscan := COALESCE((p->'Sift'->'Granules'->>'Scanned')::int, -1) = 0
             AND COALESCE((p->>'Intermediate Groups')::int, -1) = 0;
        has_stored := COALESCE((p->>'Pre-Aggregated Granules')::int, 0) > 0
                  AND COALESCE((p->>'Stored Preaggregate Arms')::int, 0) > 0;
    ELSE
        has_idx := COALESCE(p->>'Derived Index', '') = p_expect_idx;
        zscan := COALESCE((p->'Sift'->'Granules'->>'Scanned')::int, -1) = 0;
        has_stored := COALESCE((p->'Sift'->'Granules'->>'Answered From Stored Aggregates')::int, 0) > 0;
    END IF;

    IF p_require_zero AND NOT zscan THEN
        RAISE WARNING '% scanned rows, snapshot %, plan %', p_case, pg_current_snapshot(), p;
    END IF;

    EXECUTE 'DROP TABLE IF EXISTS pg_temp._q_on';
    EXECUTE 'DROP TABLE IF EXISTS pg_temp._q_off';
    EXECUTE 'CREATE TEMP TABLE _q_on AS ' || p_sql;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _q_off AS ' || p_sql;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT
        (SELECT count(*) FROM (SELECT * FROM pg_temp._q_on EXCEPT ALL SELECT * FROM pg_temp._q_off) a) +
        (SELECT count(*) FROM (SELECT * FROM pg_temp._q_off EXCEPT ALL SELECT * FROM pg_temp._q_on) b)
    INTO diff_cnt;

    RETURN QUERY SELECT p_case, (has_idx AND (zscan OR NOT p_require_zero) AND has_stored AND diff_cnt = 0), zscan, has_stored, diff_cnt;
END;
$$;

SELECT $q$
    SELECT (f.doc2 ->> 'k') AS dk,
           round(avg((r.v #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.id) FILTER (WHERE (r.v #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM facts f
    CROSS JOIN LATERAL jsonb_each(f.doc1) AS r(k, v)
    WHERE f.ent_id BETWEEN 1 AND 12
      AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-11-01'
    GROUP BY 1
    $q$ AS map_group_by \gset
SELECT * FROM pg_temp.verify_query('A1_map_group_by', :'map_group_by', 'preagg_map', false);
SET work_mem = '64kB';
SELECT * FROM pg_temp.verify_query('A1_map_spill_64', :'map_group_by', 'preagg_map', false);
RESET work_mem;

SELECT * FROM pg_temp.verify_query(
    'A2_map_where_eq',
    $q$
    SELECT r.k AS mk,
           round(avg((r.v #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.id) FILTER (WHERE (r.v #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM facts f
    CROSS JOIN LATERAL jsonb_each(f.doc1) AS r(k, v)
    WHERE f.ent_id BETWEEN 1 AND 12
      AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-11-01'
      AND (f.doc2 ->> 'k') = 'v1'
    GROUP BY 1
    $q$,
    'preagg_map', false
);

SELECT * FROM pg_temp.verify_query(
    'A3_map_case_in_codes',
    $q$
    SELECT CASE WHEN (f.doc2 ->> 'k') IN (SELECT code FROM codes)
                THEN (f.doc2 ->> 'k') ELSE 'other' END AS dk_bucket,
           round(avg((r.v #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.id) FILTER (WHERE (r.v #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM facts f
    CROSS JOIN LATERAL jsonb_each(f.doc1) AS r(k, v)
    WHERE f.ent_id BETWEEN 1 AND 12
      AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-11-01'
    GROUP BY 1
    $q$,
    'preagg_map', false
);

SELECT * FROM pg_temp.verify_query(
    'B1_list_single',
    $q$
    SELECT (f.doc2 ->> 'k') AS dk,
           it.k1,
           round(avg(it.val)::numeric, 6) AS avg_v,
           count(it.val) AS cnt_v,
           count(*) FILTER (WHERE it.val >= 8.0) AS hi_cnt
    FROM facts f
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc2 -> 'items') AS it(k1 text, k2 text, tag text, val float8)
    WHERE f.ent_id BETWEEN 1 AND 12
      AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-11-01'
    GROUP BY 1, 2
    $q$,
    'preagg_list', false
);

SELECT * FROM pg_temp.verify_query(
    'B2_list_two_level',
    $q$
    WITH per_fact AS (
        SELECT f.id, (f.doc2 ->> 'k') AS dk, avg(it.val) AS fact_avg, count(it.val) AS fact_cnt
        FROM facts f
        CROSS JOIN LATERAL jsonb_to_recordset(f.doc2 -> 'items') AS it(k1 text, k2 text, tag text, val float8)
        WHERE f.ent_id BETWEEN 1 AND 12
          AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-11-01'
        GROUP BY f.id, (f.doc2 ->> 'k')
    )
    SELECT dk, round(avg(fact_avg)::numeric, 6) AS avg_v, sum(fact_cnt) AS sum_cnt, count(*) AS fact_rows
    FROM per_fact
    GROUP BY dk
    $q$,
    'preagg_list', true
);

SELECT * FROM pg_temp.verify_query(
    'C1_list_lookup_two_level',
    $q$
    WITH items AS NOT MATERIALIZED (
        SELECT f.id, (f.doc2 ->> 'k') AS dk,
               CASE WHEN jsonb_exists(f.doc2, 'fixed') THEN i.k1 ELSE r.out_k1 END AS out_k1,
               i.val
        FROM facts f
        JOIN ents e ON e.id = f.ent_id
        JOIN LATERAL (SELECT k1, k2, tag, val FROM jsonb_to_recordset(f.doc2 -> 'items') AS x(k1 text, k2 text, tag text, val float8)) i ON true
        LEFT JOIN LATERAL (
            SELECT m.out_k1, m.out_k2 FROM maps m
            WHERE COALESCE(m.scopes, '{}'::integer[]) = '{}'::integer[] AND m.out_k1 IS NOT NULL
              AND m.kind = e.kind AND m.k1 = i.k1 AND m.k2 = i.k2 AND NOT jsonb_exists(f.doc2, 'fixed')
            LIMIT 1
        ) r ON true
        WHERE f.ent_id BETWEEN 1 AND 12
          AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-11-01'
    )
    SELECT dk, out_k1, round(avg(fact_avg)::numeric, 6) AS avg_v, sum(fact_cnt) AS sum_cnt, count(*) AS fact_rows
    FROM (SELECT id, dk, out_k1, avg(val) AS fact_avg, count(val) AS fact_cnt FROM items WHERE out_k1 IS NOT NULL GROUP BY id, dk, out_k1) a
    GROUP BY dk, out_k1
    $q$,
    'preagg_list_lookup', true
);

-- DML + incremental refresh + sift.check
INSERT INTO facts (id, ent_id, dt, doc1, doc2)
VALUES
    (20001, 3, DATE '2025-05-10', '{"m1": 9.0, "m2": 5.0}', '{"k": "v5", "items": [{"k1": "a1", "k2": "b1", "tag": "t1", "val": 9.0}]}'),
    (20002, 3, DATE '2025-05-11', '{"m1": 7.0}', '{"items": [{"k1": "a2", "k2": "b2", "tag": "t2", "val": 7.0}]}');
UPDATE facts SET doc2 = jsonb_set(doc2, '{k}', '"v2"') WHERE id IN (1, 2, 3, 4, 5);
DELETE FROM facts WHERE id IN (6, 7, 8, 9, 10);

SELECT count(*) > 0 AS col_maint_ok FROM sift.maintain('col_idx');
SELECT count(*) > 0 AS map_maint_ok FROM sift.maintain('preagg_map');
SELECT count(*) > 0 AS list_maint_ok FROM sift.maintain('preagg_list');
SELECT count(*) > 0 AS ll_maint_ok FROM sift.maintain('preagg_list_lookup');

SELECT 'check_post_maint',
       (SELECT count(*) FROM sift.check('preagg_map', true)) AS map_err,
       (SELECT count(*) FROM sift.check('preagg_list', true)) AS list_err,
       (SELECT count(*) FROM sift.check('preagg_list_lookup', true)) AS ll_err;

SELECT * FROM pg_temp.verify_query(
    'D1_post_maint_map',
    $q$
    SELECT (f.doc2 ->> 'k') AS dk,
           round(avg((r.v #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS cnt_id
    FROM facts f
    CROSS JOIN LATERAL jsonb_each(f.doc1) AS r(k, v)
    WHERE f.ent_id BETWEEN 1 AND 12
      AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-11-01'
    GROUP BY 1
    $q$,
    'preagg_map', false, false
);

SELECT * FROM pg_temp.verify_query(
    'D2_post_maint_list_two_level',
    $q$
    WITH per_fact AS (
        SELECT f.id, (f.doc2 ->> 'k') AS dk, avg(it.val) AS fact_avg, count(it.val) AS fact_cnt
        FROM facts f
        CROSS JOIN LATERAL jsonb_to_recordset(f.doc2 -> 'items') AS it(k1 text, k2 text, tag text, val float8)
        WHERE f.ent_id BETWEEN 1 AND 12
          AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-11-01'
        GROUP BY f.id, (f.doc2 ->> 'k')
    )
    SELECT dk, round(avg(fact_avg)::numeric, 6) AS avg_v, sum(fact_cnt) AS sum_cnt, count(*) AS fact_rows
    FROM per_fact
    GROUP BY dk
    $q$,
    'preagg_list', true, false
);

DROP SCHEMA preagg_fact_jsonb_dim_unnest CASCADE;
