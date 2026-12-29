-- Wave 2 Delta Optimizations: broad & fast sift_preagg unmaintained delta usage:
--   1. Two-Level query-pruned col_delta bloom (bulk update to unqueried dim in stored.inputs)
--   2. Per-granule stale-lookup fallback instead of whole-arm bail (first granule stale, second clean)
--   3. elem_live_subtract_inner: has_batch_cd/has_applied_cd (prior_patch diffing) + ndistinct > 0
--   4. Unseen dictionary string in UPDATE on SIFT_PDIM_DICT32 dims (scalar + two-level)
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE w2_res(
    stage text,
    parity_ok bool,
    stored_grans bigint,
    raw_grans bigint
);

CREATE PROCEDURE pg_temp.w2_check(p_stage text, p_q text) LANGUAGE plpgsql AS $$
DECLARE
    pg18 boolean := current_setting('server_version_num')::int >= 180000;
    j jsonb;
    g jsonb;
    d int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE _ref AS ' || p_q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF' ||
            CASE WHEN pg18 THEN ', SIFT' ELSE '' END ||
            ', FORMAT JSON) CREATE TEMP TABLE _got AS ' || p_q INTO j;

    SELECT count(*) INTO d FROM (
        (TABLE _ref EXCEPT ALL TABLE _got)
        UNION ALL
        (TABLE _got EXCEPT ALL TABLE _ref)
    ) x;

    g := jsonb_path_query_first(j, '$.**.Sift.Granules');

    INSERT INTO w2_res VALUES (
        p_stage,
        d = 0,
        coalesce((g->>'Answered From Stored Aggregates')::bigint, 0),
        coalesce((g->>'Scanned')::bigint, 0)
    );

    DROP TABLE _ref, _got;
END $$;

-- 1) Two-Level query-pruned col_delta bloom:
--    extra_dim is in stored.inputs, updated on ALL 512 rows (> delta_row_limit),
--    but NOT referenced by the query -> must stay on stored preagg with 0 raw scans.
CREATE TABLE w2_two (
    id int PRIMARY KEY,
    part_k int NOT NULL,
    region int NOT NULL,
    extra_dim text NOT NULL,
    items jsonb NOT NULL
);
INSERT INTO w2_two
SELECT g, (g % 4) + 1, (g % 3) + 1, 'ex' || (g % 5),
       jsonb_build_array(jsonb_build_object('cat', 'c' || ((g % 3) + 1), 'val', ((g % 10) + 1)::float8))
FROM generate_series(1, 512) g;
CREATE INDEX w2_two_col ON w2_two USING sift_col (id, part_k, region, extra_dim, items)
    WITH (key_order = 'part_k, id', paths = 'items[]{cat astext, val float8}', preagg = 'off');
CREATE INDEX w2_two_pa ON w2_two USING sift_preagg (part_k, region, extra_dim)
    WITH (base = 'w2_two_col', unnest = 'items', dims = 'cat',
          measures = 'avg(val), count(val), per_fact', granularity = 'granule');
VACUUM ANALYZE w2_two;

UPDATE w2_two SET extra_dim = 'bulk_unqueried_val';
CALL pg_temp.w2_check('two_pruned_bloom',
    $$SELECT region, cat, round(avg(f_avg)::numeric, 6), count(*)
      FROM (
          SELECT f.id, f.region, e->>'cat' AS cat, avg((e->>'val')::float8) AS f_avg
          FROM w2_two f, LATERAL jsonb_array_elements(f.items) e
          GROUP BY f.id, f.region, e->>'cat'
      ) s GROUP BY 1, 2 ORDER BY 1, 2$$);

-- 2) Per-granule stale-lookup fallback instead of whole-arm bail:
--    Two yearly parts (2020 = entity 1 / k1, 2021 = entity 2 / k2).
--    Update dim_rules ONLY for k1 -> first granule is stale, second granule stays clean.
CREATE TABLE w2_lu_entity (id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO w2_lu_entity VALUES (1, 'k1'), (2, 'k2');
CREATE TABLE w2_lu_rules (
    id int PRIMARY KEY,
    kind text NOT NULL,
    tag text NOT NULL,
    code text NOT NULL,
    label_a text NOT NULL,
    label_b text NOT NULL,
    ids int[]
);
INSERT INTO w2_lu_rules VALUES
    (1, 'k1', 't1', 'c1', 'a1', 'b1', NULL),
    (2, 'k1', 't2', 'c2', 'a2', 'b2', NULL),
    (3, 'k2', 't1', 'c1', 'a3', 'b3', NULL),
    (4, 'k2', 't2', 'c2', 'a4', 'b4', NULL);
CREATE UNIQUE INDEX w2_lu_rules_key ON w2_lu_rules(kind, tag, code);

CREATE TABLE w2_lu_facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    doc jsonb NOT NULL,
    inactive timestamp
);
INSERT INTO w2_lu_facts
SELECT g,
       CASE WHEN g <= 256 THEN 1 ELSE 2 END,
       CASE WHEN g <= 256 THEN date '2020-01-01' + (g % 28) ELSE date '2021-01-01' + (g % 28) END,
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('tag', 't' || ((g % 2) + 1), 'code', 'c' || ((g % 2) + 1), 'flag', 'x', 'val', ((g % 10) + 1)::float8)
       )) || CASE WHEN g % 13 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb,
       NULL
FROM generate_series(1, 512) g;
VACUUM (FREEZE, ANALYZE) w2_lu_entity, w2_lu_rules, w2_lu_facts;

CREATE INDEX w2_lu_ent_log ON w2_lu_entity USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX w2_lu_rul_log ON w2_lu_rules USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX w2_lu_col ON w2_lu_facts USING sift_col(id, entity_id, event_date, doc, inactive)
    WITH (key_order = 'entity_id, event_date', time_slice = '1 year',
          paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}', preagg = 'off');

SELECT $$entity_id -> w2_lu_entity(id, kind) | w2_lu_rules(kind, tag=tag, code=code) -> (label_a, label_b) $$ ||
       $$where COALESCE(ids, '{}'::integer[]) = '{}'::integer[] AND label_a IS NOT NULL bypass doc.fixed$$ AS w2_lookup \gset

CREATE INDEX w2_lu_pa ON w2_lu_facts USING sift_preagg(entity_id, date_trunc('month', event_date::timestamp))
    WITH (base = 'w2_lu_col', unnest = 'doc.items', dims = 'label_a, label_b',
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          element_enum = flag, list_lookup = :'w2_lookup', granularity = 'part')
    WHERE inactive IS NULL;
VACUUM ANALYZE w2_lu_facts;

-- Make ONLY k1 (2020, first granule) stale; k2 (2021, second granule) remains clean.
UPDATE w2_lu_rules SET label_a = 'a1_updated' WHERE id = 1;
CALL pg_temp.w2_check('two_stale_first_gran',
    $$WITH chosen AS MATERIALIZED (SELECT * FROM w2_lu_entity WHERE id IN (1, 2)),
      active AS NOT MATERIALIZED (
          SELECT f.id, f.entity_id, e.kind, f.doc FROM w2_lu_facts f JOIN chosen e ON e.id = f.entity_id
          WHERE inactive IS NULL AND event_date BETWEEN '2020-01-01' AND '2021-01-31'
      ), expanded AS NOT MATERIALIZED (
          SELECT f.id, entity_id,
                 CASE WHEN jsonb_exists(doc, 'fixed') THEN i.tag ELSE r.label_a END AS a,
                 CASE WHEN jsonb_exists(doc, 'fixed') THEN i.code ELSE r.label_b END AS b,
                 i.val
          FROM active f CROSS JOIN LATERAL jsonb_to_recordset(doc['items']) i(tag text, code text, flag text, val float8)
          LEFT JOIN LATERAL (
              SELECT label_a, label_b FROM w2_lu_rules m
              WHERE coalesce(ids, '{}'::int[]) = '{}'::int[] AND label_a IS NOT NULL
                AND m.kind = f.kind AND m.tag = i.tag AND m.code = i.code
                AND NOT jsonb_exists(doc, 'fixed')
              LIMIT 1
          ) r ON true
          WHERE i.val IS NOT NULL
      )
      SELECT a, b, round(avg(v)::numeric, 6), count(*) FROM (
          SELECT id, a, b, avg(val) AS v FROM expanded WHERE a IS NOT NULL GROUP BY 1, 2, 3
      ) s GROUP BY 1, 2 ORDER BY 1, 2$$);

-- 3a) Chained UPDATE + DELETE after settled SIFT_DERIVED_BATCH_CD (prior_patch diffing)
CREATE TABLE w2_chain (
    id int PRIMARY KEY,
    part_k int NOT NULL,
    region int NOT NULL,
    items jsonb NOT NULL
);
INSERT INTO w2_chain
SELECT g, (g % 4) + 1, (g % 3) + 1,
       jsonb_build_array(jsonb_build_object('cat', 'c' || ((g % 3) + 1), 'val', ((g % 10) + 1)::float8))
FROM generate_series(1, 512) g;
VACUUM (FREEZE, ANALYZE) w2_chain;
CREATE INDEX w2_chain_col ON w2_chain USING sift_col (id, part_k, region, items)
    WITH (key_order = 'part_k, id', paths = 'items[]{cat astext, val float8}', preagg = 'off');
CREATE INDEX w2_chain_pa ON w2_chain USING sift_preagg (part_k, region)
    WITH (base = 'w2_chain_col', unnest = 'items', dims = 'cat',
          measures = 'count(val), sum(val)', granularity = 'granule');
VACUUM (FREEZE, ANALYZE) w2_chain;

UPDATE w2_chain SET region = 2 WHERE id IN (10, 110);
VACUUM (FREEZE) w2_chain;
SELECT sift.maintain('w2_chain_pa') \g /dev/null
DELETE FROM w2_chain WHERE id IN (30, 130);
CALL pg_temp.w2_check('elem_batch_cd_del',
    $$SELECT part_k, region, e->>'cat', count((e->>'val')::float8), round(sum((e->>'val')::float8)::numeric, 2)
      FROM w2_chain, LATERAL jsonb_array_elements(items) e
      GROUP BY 1, 2, 3 ORDER BY 1, 2, 3$$);

UPDATE w2_chain SET region = 3 WHERE id IN (10, 20, 120);
CALL pg_temp.w2_check('elem_batch_cd_chained',
    $$SELECT part_k, region, e->>'cat', count((e->>'val')::float8), round(sum((e->>'val')::float8)::numeric, 2)
      FROM w2_chain, LATERAL jsonb_array_elements(items) e
      GROUP BY 1, 2, 3 ORDER BY 1, 2, 3$$);

-- 3b) ndistinct > 0 on element cube: both non-distinct query and COUNT(DISTINCT id) query
CREATE TABLE w2_dist (
    id int PRIMARY KEY,
    part_k int NOT NULL,
    region int NOT NULL,
    doc jsonb NOT NULL
);
INSERT INTO w2_dist
SELECT g, (g % 4) + 1, (g % 3) + 1,
       jsonb_build_object('k1', ((g % 10) + 1)::float8, 'k2', ((g % 5) + 1)::float8)
FROM generate_series(1, 512) g;
CREATE INDEX w2_dist_col ON w2_dist USING sift_col (id, part_k, region, doc)
    WITH (key_order = 'part_k, id', paths = 'doc.* float8', preagg = 'off');
CREATE INDEX w2_dist_pa ON w2_dist USING sift_preagg (part_k, region)
    WITH (base = 'w2_dist_col', unnest = 'doc.*',
          measures = 'avg(value), count(value), count(distinct id)', granularity = 'granule');
VACUUM ANALYZE w2_dist;

DELETE FROM w2_dist WHERE id IN (15, 115);
UPDATE w2_dist SET region = 3 WHERE id IN (25, 125);
CALL pg_temp.w2_check('elem_ndist_no_dist_read',
    $$SELECT part_k, region, k, count(v::float8), round(avg(v::float8)::numeric, 2)
      FROM w2_dist, LATERAL jsonb_each_text(doc) AS e(k, v)
      GROUP BY 1, 2, 3 ORDER BY 1, 2, 3$$);
CALL pg_temp.w2_check('elem_ndist_with_dist_read',
    $$SELECT part_k, region, k, count(DISTINCT id), round(avg(v::float8)::numeric, 2)
      FROM w2_dist, LATERAL jsonb_each_text(doc) AS e(k, v)
      GROUP BY 1, 2, 3 ORDER BY 1, 2, 3$$);

-- 4) Unseen dictionary string in UPDATE on SIFT_PDIM_DICT32 dim (scalar + two-level)
CREATE TABLE w2_dict (
    id int PRIMARY KEY,
    part_k int NOT NULL,
    tag text NOT NULL,
    amount int NOT NULL
);
INSERT INTO w2_dict
SELECT g, (g % 4) + 1, (ARRAY['alpha', 'beta', 'gamma'])[(g % 3) + 1], (g % 100) + 1
FROM generate_series(1, 512) g;
CREATE INDEX w2_dict_col ON w2_dict USING sift_col (id, part_k, tag, amount)
    WITH (key_order = 'part_k, id', preagg = 'off');
CREATE INDEX w2_dict_pa ON w2_dict USING sift_preagg (part_k, tag)
    WITH (base = 'w2_dict_col', measures = 'count(*), sum(amount)', granularity = 'granule');
VACUUM ANALYZE w2_dict;

UPDATE w2_dict SET tag = 'unseen_omega' WHERE id IN (10, 110);
CALL pg_temp.w2_check('scalar_unseen_dict_upd',
    $$SELECT part_k, tag, count(*), sum(amount)
      FROM w2_dict GROUP BY 1, 2 ORDER BY 1, 2$$);

UPDATE w2_two SET items = jsonb_build_array(jsonb_build_object('cat', 'c_unseen_z', 'val', 9.0::float8))
WHERE id IN (10, 110);
CALL pg_temp.w2_check('two_unseen_dict_upd',
    $$SELECT region, cat, round(avg(f_avg)::numeric, 6), count(*)
      FROM (
          SELECT f.id, f.region, e->>'cat' AS cat, avg((e->>'val')::float8) AS f_avg
          FROM w2_two f, LATERAL jsonb_array_elements(f.items) e
          GROUP BY f.id, f.region, e->>'cat'
      ) s GROUP BY 1, 2 ORDER BY 1, 2$$);

SELECT stage,
       parity_ok,
       CASE WHEN current_setting('server_version_num')::int >= 180000 THEN
           (stored_grans = 1)
           AND (raw_grans = CASE WHEN stage = 'two_stale_first_gran' THEN 1 ELSE 0 END)
       ELSE true END AS grans_ok
FROM w2_res;

DROP PROCEDURE pg_temp.w2_check(text, text);
DROP TABLE w2_res, w2_dict, w2_dist, w2_chain, w2_lu_facts, w2_lu_rules, w2_lu_entity, w2_two;
DROP EXTENSION pg_sift;
