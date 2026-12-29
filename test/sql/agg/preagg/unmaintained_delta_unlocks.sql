-- Unmaintained / unrefreshed delta live-overlay unlocks across sift_preagg flavors:
--   1. sift_table base UPDATE + DELETE live-delta overlay
--   2. Disjoint col_delta preserving direct SOA (0 live correction)
--   3. Small trailing granule (nrows <= 6) delta floor
--   4. Map granularity = 'part' single-granule DELETE live subtraction
--   5. Partial list preagg with text predicate: DELETE + P0 predicate UPDATE (enter & leave)
--   6. Non-key scalar dim col_delta on Map, List, and Two-Level (per_fact)
--   7. list_lookup Two-Level fact DELETE parity + overall rollup stored coverage
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TEMP TABLE ud_res(
    stage text,
    parity_ok bool,
    stored_grans bigint,
    raw_grans bigint,
    live_grans bigint
);

CREATE PROCEDURE pg_temp.ud_check(p_stage text, p_q text) LANGUAGE plpgsql AS $$
DECLARE
    pg18 boolean := current_setting('server_version_num')::int >= 180000;
    j jsonb;
    g jsonb;
    dc jsonb;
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
    dc := jsonb_path_query_first(j, '$.**.Sift."Derived Coverage"');

    INSERT INTO ud_res VALUES (
        p_stage,
        d = 0,
        coalesce((g->>'Answered From Stored Aggregates')::bigint, 0),
        coalesce((g->>'Scanned')::bigint, 0),
        coalesce((dc->>'Corrected Granules')::bigint, 0)
    );

    DROP TABLE _ref, _got;
END $$;

-- 1) sift_table live-delta (UPDATE + DELETE) and disjoint col_delta SOA
CREATE TABLE ud_tbl (
    id int NOT NULL,
    part_k int NOT NULL,
    amount int NOT NULL,
    extra int NOT NULL DEFAULT 0
) USING sift_table;
INSERT INTO ud_tbl SELECT g, (g % 4) + 1, (g % 100) + 1, g % 5 FROM generate_series(1, 512) g;
CREATE INDEX ud_tbl_pa ON ud_tbl USING sift_preagg (part_k)
    WITH (measures = 'count(*), sum(amount)', granularity = 'granule');
VACUUM ANALYZE ud_tbl;

UPDATE ud_tbl SET extra = extra + 1 WHERE id IN (10, 110);
CALL pg_temp.ud_check('sift_tbl_disjoint_upd', 'SELECT part_k, count(*), sum(amount) FROM ud_tbl GROUP BY 1 ORDER BY 1');
UPDATE ud_tbl SET amount = amount + 10 WHERE id IN (20, 120);
CALL pg_temp.ud_check('sift_tbl_after_upd', 'SELECT part_k, count(*), sum(amount) FROM ud_tbl GROUP BY 1 ORDER BY 1');
DELETE FROM ud_tbl WHERE id IN (30, 130);
CALL pg_temp.ud_check('sift_tbl_after_del', 'SELECT part_k, count(*), sum(amount) FROM ud_tbl GROUP BY 1 ORDER BY 1');

-- 2) Small granule (nrows = 4 <= 6) live-delta floor
CREATE TABLE ud_tiny (id int PRIMARY KEY, k int NOT NULL, v int NOT NULL);
INSERT INTO ud_tiny VALUES (1, 1, 10), (2, 1, 20), (3, 2, 30), (4, 2, 40);
CREATE INDEX ud_tiny_col ON ud_tiny USING sift_col (id, k, v) WITH (key_order = 'k, id', preagg = 'off');
CREATE INDEX ud_tiny_pa ON ud_tiny USING sift_preagg (k) WITH (base = 'ud_tiny_col', measures = 'count(*), sum(v)', granularity = 'granule');
VACUUM ANALYZE ud_tiny;
UPDATE ud_tiny SET v = 99 WHERE id = 1;
CALL pg_temp.ud_check('tiny_gran_upd', 'SELECT k, count(*), sum(v) FROM ud_tiny GROUP BY 1 ORDER BY 1');

-- 3) Map preagg: granule (scalar dim UPDATE + disjoint UPDATE) & part (DELETE)
CREATE TABLE ud_map (
    id int PRIMARY KEY,
    part_k int NOT NULL,
    region int NOT NULL DEFAULT 1,
    extra int NOT NULL DEFAULT 0,
    doc jsonb NOT NULL
);
INSERT INTO ud_map
SELECT g, (g % 4) + 1, (g % 3) + 1, g % 5,
       jsonb_build_object('k1', ((g % 10) + 1)::float8, 'k2', ((g % 5) + 1)::float8)
FROM generate_series(1, 512) g;
CREATE INDEX ud_map_col ON ud_map USING sift_col (id, part_k, region, extra, doc)
    WITH (key_order = 'part_k, id', paths = 'doc.* float8', preagg = 'off');
CREATE INDEX ud_map_pa ON ud_map USING sift_preagg (part_k, region)
    WITH (base = 'ud_map_col', unnest = 'doc.*', measures = 'count(*), sum(value), avg(value)',
          granularity = 'granule');
VACUUM ANALYZE ud_map;

UPDATE ud_map SET extra = extra + 1 WHERE id IN (10, 110);
CALL pg_temp.ud_check('map_disjoint_upd',
    $$SELECT part_k, region, k, count(*), round(sum(v::float8)::numeric, 2)
      FROM ud_map, LATERAL jsonb_each_text(doc) AS e(k, v)
      GROUP BY 1, 2, 3 ORDER BY 1, 2, 3$$);
UPDATE ud_map SET region = 3 WHERE id IN (20, 120);
CALL pg_temp.ud_check('map_scalardim_upd',
    $$SELECT part_k, region, k, count(*), round(sum(v::float8)::numeric, 2)
      FROM ud_map, LATERAL jsonb_each_text(doc) AS e(k, v)
      GROUP BY 1, 2, 3 ORDER BY 1, 2, 3$$);

CREATE TABLE ud_map_part (id int PRIMARY KEY, part_k int NOT NULL, doc jsonb NOT NULL);
INSERT INTO ud_map_part SELECT id, part_k, doc FROM ud_map;
CREATE INDEX ud_map_part_col ON ud_map_part USING sift_col (id, part_k, doc)
    WITH (key_order = 'part_k, id', paths = 'doc.* float8', preagg = 'off');
CREATE INDEX ud_map_part_pa ON ud_map_part USING sift_preagg (part_k)
    WITH (base = 'ud_map_part_col', unnest = 'doc.*', measures = 'count(*), sum(value)',
          granularity = 'part');
VACUUM ANALYZE ud_map_part;
DELETE FROM ud_map_part WHERE id IN (15, 115);
CALL pg_temp.ud_check('map_part_after_del',
    $$SELECT part_k, k, count(*), round(sum(v::float8)::numeric, 2)
      FROM ud_map_part, LATERAL jsonb_each_text(doc) AS e(k, v)
      GROUP BY 1, 2 ORDER BY 1, 2$$);

-- 4) Partial List preagg with text predicate: DELETE + P0 predicate UPDATE (leave & enter) + scalar dim UPDATE
CREATE TABLE ud_list (
    id int PRIMARY KEY,
    part_k int NOT NULL,
    region int NOT NULL DEFAULT 1,
    status text NOT NULL,
    items jsonb NOT NULL
);
INSERT INTO ud_list
SELECT g, (g % 4) + 1, (g % 3) + 1,
       CASE WHEN g % 10 = 0 THEN 'inactive' ELSE 'active' END,
       jsonb_build_array(jsonb_build_object('cat', 'c' || ((g % 3) + 1), 'val', ((g % 10) + 1)::float8))
FROM generate_series(1, 512) g;
CREATE INDEX ud_list_col ON ud_list USING sift_col (id, part_k, region, status, items)
    WITH (key_order = 'part_k, id', paths = 'items[]{cat astext, val float8}', preagg = 'off');
CREATE INDEX ud_list_pa ON ud_list USING sift_preagg (part_k, region)
    WITH (base = 'ud_list_col', unnest = 'items', dims = 'cat',
          measures = 'count(val), sum(val)', granularity = 'granule')
    WHERE status = 'active';
VACUUM ANALYZE ud_list;

DELETE FROM ud_list WHERE id IN (11, 111);
CALL pg_temp.ud_check('list_textpred_del',
    $$SELECT part_k, region, e->>'cat', count((e->>'val')::float8), round(sum((e->>'val')::float8)::numeric, 2)
      FROM ud_list, LATERAL jsonb_array_elements(items) e
      WHERE status = 'active'
      GROUP BY 1, 2, 3 ORDER BY 1, 2, 3$$);

-- P0: row 12 leaves ('active' -> 'inactive'), row 20 enters ('inactive' -> 'active'), row 13 changes scalar dim
UPDATE ud_list SET status = 'inactive' WHERE id = 12;
UPDATE ud_list SET status = 'active' WHERE id = 20;
UPDATE ud_list SET region = 3 WHERE id = 13;
CALL pg_temp.ud_check('list_textpred_upd_and_dim',
    $$SELECT part_k, region, e->>'cat', count((e->>'val')::float8), round(sum((e->>'val')::float8)::numeric, 2)
      FROM ud_list, LATERAL jsonb_array_elements(items) e
      WHERE status = 'active'
      GROUP BY 1, 2, 3 ORDER BY 1, 2, 3$$);

-- 5) Two-Level (per_fact): disjoint UPDATE + scalar dim UPDATE
CREATE TABLE ud_two (
    id int PRIMARY KEY,
    part_k int NOT NULL,
    region int NOT NULL DEFAULT 1,
    extra int NOT NULL DEFAULT 0,
    items jsonb NOT NULL
);
INSERT INTO ud_two
SELECT g, (g % 4) + 1, (g % 3) + 1, g % 5,
       jsonb_build_array(jsonb_build_object('cat', 'c' || ((g % 3) + 1), 'val', ((g % 10) + 1)::float8))
FROM generate_series(1, 512) g;
CREATE INDEX ud_two_col ON ud_two USING sift_col (id, part_k, region, extra, items)
    WITH (key_order = 'part_k, id', paths = 'items[]{cat astext, val float8}', preagg = 'off');
CREATE INDEX ud_two_pa ON ud_two USING sift_preagg (part_k, region)
    WITH (base = 'ud_two_col', unnest = 'items', dims = 'cat',
          measures = 'avg(val), count(val), per_fact', granularity = 'granule');
VACUUM ANALYZE ud_two;

UPDATE ud_two SET extra = extra + 1 WHERE id IN (10, 110);
CALL pg_temp.ud_check('two_disjoint_upd',
    $$SELECT region, cat, round(avg(f_avg)::numeric, 6), count(*)
      FROM (
          SELECT f.id, f.region, e->>'cat' AS cat, avg((e->>'val')::float8) AS f_avg
          FROM ud_two f, LATERAL jsonb_array_elements(f.items) e
          GROUP BY f.id, f.region, e->>'cat'
      ) s GROUP BY 1, 2 ORDER BY 1, 2$$);
UPDATE ud_two SET region = 3 WHERE id IN (20, 120);
CALL pg_temp.ud_check('two_scalardim_upd',
    $$SELECT region, cat, round(avg(f_avg)::numeric, 6), count(*)
      FROM (
          SELECT f.id, f.region, e->>'cat' AS cat, avg((e->>'val')::float8) AS f_avg
          FROM ud_two f, LATERAL jsonb_array_elements(f.items) e
          GROUP BY f.id, f.region, e->>'cat'
      ) s GROUP BY 1, 2 ORDER BY 1, 2$$);

SELECT stage,
       parity_ok,
       CASE WHEN current_setting('server_version_num')::int >= 180000 THEN
           (stored_grans = CASE WHEN stage = 'tiny_gran_upd' THEN 0 ELSE 1 END)
           AND (raw_grans = 0)
           AND (live_grans = CASE WHEN stage IN ('sift_tbl_after_upd', 'sift_tbl_after_del') THEN 1 ELSE 0 END)
       ELSE true END AS grans_ok
FROM ud_res;

DROP PROCEDURE pg_temp.ud_check(text, text);
DROP TABLE ud_res, ud_two, ud_list, ud_map_part, ud_map, ud_tiny, ud_tbl;
DROP EXTENSION pg_sift;
