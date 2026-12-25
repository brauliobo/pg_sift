-- Format 2 sift_col indexes must apply plain_index_for_rows_only() on
-- aggregate / GROUP BY / DISTINCT queries covered by the index so PG's
-- Bitmap Index Scan + Bitmap Heap Scan does not hijack Sift Aggregate
-- (or waste planning buffers) on short-window OR predicates, while still
-- keeping bitmap/index scans available for plain row queries and when
-- sift.enable_agg = off.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;

CREATE TABLE ents (
    id int PRIMARY KEY,
    c1 text NOT NULL,
    c2 text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO ents
SELECT g, 't' || (g % 3), CASE WHEN g % 20 = 1 THEN 'g1' ELSE 'g2' END
FROM generate_series(1, 400) AS g;

CREATE TABLE facts (
    id         bigint PRIMARY KEY,
    ent_id     int NOT NULL,
    dt         date NOT NULL,
    deleted_at timestamptz,
    doc        jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (id, ent_id, dt, deleted_at, doc)
SELECT g,
       1 + (g % 400),
       DATE '2017-01-01' + ((g % 3650)::int),
       NULL,
       jsonb_build_object(
           'items',
           jsonb_build_array(
               jsonb_build_object('k1', 'c' || (g % 5),       'k2', 's' || (g % 3),       'tag', 'pos', 'val', 8.0),
               jsonb_build_object('k1', 'c' || ((g + 1) % 5), 'k2', 's' || ((g + 1) % 3), 'tag', 'neg', 'val', 4.0)
           )
       )
FROM generate_series(1, 40000) AS g;

VACUUM (FREEZE, ANALYZE) ents, facts;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, deleted_at, doc)
WITH (
    key_order = 'ent_id, dt',
    paths = 'doc.items[]{k1 astext, k2 astext, tag astext, val float8}, doc.flag astext',
    preagg = basic
);
ANALYZE facts;

SELECT sift._test_index_format('col_idx') AS format_major;

SET random_page_cost = 1.1;

CREATE FUNCTION pg_temp.plan_check(q text, OUT used_sift_agg bool, OUT used_col_am bool, OUT plan_bufs int)
LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
BEGIN
    EXECUTE 'EXPLAIN (BUFFERS, FORMAT JSON) ' || q INTO j;
    used_sift_agg := jsonb_path_exists(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    used_col_am := jsonb_path_exists(j, 'strict $.** ? (@."Index Name" == "col_idx")');
    plan_bufs := COALESCE((j #>> '{0,Planning,Shared Hit Blocks}')::int, 0)
               + COALESCE((j #>> '{0,Planning,Shared Read Blocks}')::int, 0);
END $$;

-- Warm relcache / catalog caches once, then verify the warm plan uses Sift Aggregate
-- without Bitmap Index Scan / Bitmap Heap Scan and with low planning buffers.
SELECT count(*) >= 0 AS warmed
FROM (
    WITH scope_ents AS MATERIALIZED (
        SELECT id, c1 FROM ents WHERE c2 = 'g1'
    )
    SELECT e.c1, it.k1, it.k2
    FROM facts f
    JOIN scope_ents e ON e.id = f.ent_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(k1 text, k2 text, tag text, val float8)
    WHERE f.deleted_at IS NULL
      AND NOT jsonb_exists(f.doc, 'flag')
      AND it.val IS NOT NULL
      AND (
            (f.dt >= DATE '2025-12-14' AND f.dt <= DATE '2025-12-15')
         OR (f.dt >= DATE '2024-12-14' AND f.dt <= DATE '2024-12-15')
      )
    GROUP BY e.c1, it.k1, it.k2
) w;

SELECT used_sift_agg, used_col_am, plan_bufs <= 20 AS low_plan_bufs
FROM pg_temp.plan_check($q$
    WITH scope_ents AS MATERIALIZED (
        SELECT id, c1 FROM ents WHERE c2 = 'g1'
    )
    SELECT e.c1, it.k1, it.k2
    FROM facts f
    JOIN scope_ents e ON e.id = f.ent_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(k1 text, k2 text, tag text, val float8)
    WHERE f.deleted_at IS NULL
      AND NOT jsonb_exists(f.doc, 'flag')
      AND it.val IS NOT NULL
      AND (
            (f.dt >= DATE '2025-12-14' AND f.dt <= DATE '2025-12-15')
         OR (f.dt >= DATE '2024-12-14' AND f.dt <= DATE '2024-12-15')
      )
    GROUP BY e.c1, it.k1, it.k2
$q$);

-- Parity check against sift.enable_agg = off & sift.enable_col_scan = off.
CREATE TEMP TABLE res_on AS
WITH scope_ents AS MATERIALIZED (
    SELECT id, c1 FROM ents WHERE c2 = 'g1'
)
SELECT e.c1, it.k1, it.k2
FROM facts f
JOIN scope_ents e ON e.id = f.ent_id
CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(k1 text, k2 text, tag text, val float8)
WHERE f.deleted_at IS NULL
  AND NOT jsonb_exists(f.doc, 'flag')
  AND it.val IS NOT NULL
  AND (
        (f.dt >= DATE '2025-12-14' AND f.dt <= DATE '2025-12-15')
     OR (f.dt >= DATE '2024-12-14' AND f.dt <= DATE '2024-12-15')
  )
GROUP BY e.c1, it.k1, it.k2;

SET sift.enable_agg = off;
SET sift.enable_col_scan = off;
CREATE TEMP TABLE res_off AS
WITH scope_ents AS MATERIALIZED (
    SELECT id, c1 FROM ents WHERE c2 = 'g1'
)
SELECT e.c1, it.k1, it.k2
FROM facts f
JOIN scope_ents e ON e.id = f.ent_id
CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(k1 text, k2 text, tag text, val float8)
WHERE f.deleted_at IS NULL
  AND NOT jsonb_exists(f.doc, 'flag')
  AND it.val IS NOT NULL
  AND (
        (f.dt >= DATE '2025-12-14' AND f.dt <= DATE '2025-12-15')
     OR (f.dt >= DATE '2024-12-14' AND f.dt <= DATE '2024-12-15')
  )
GROUP BY e.c1, it.k1, it.k2;
RESET sift.enable_agg;
RESET sift.enable_col_scan;

SELECT
    (SELECT count(*) FROM (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off) a) +
    (SELECT count(*) FROM (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on) b) AS parity_diffs;

-- Plain row-returning queries still keep index/bitmap scans on Format 2.
BEGIN;
SET LOCAL enable_seqscan = off;
SELECT used_sift_agg, used_col_am
FROM pg_temp.plan_check($q$
    SELECT id, ent_id FROM facts WHERE dt = DATE '2025-12-14' AND deleted_at IS NULL
$q$);
ROLLBACK;

-- When sift.enable_agg = off, index/bitmap scans remain available for aggregate queries too.
BEGIN;
SET LOCAL sift.enable_agg = off;
SET LOCAL enable_seqscan = off;
SELECT used_sift_agg, used_col_am
FROM pg_temp.plan_check($q$
    SELECT ent_id, count(*) FROM facts WHERE dt = DATE '2025-12-14' AND deleted_at IS NULL GROUP BY ent_id
$q$);
ROLLBACK;

RESET random_page_cost;
DROP TABLE res_on, res_off, facts, ents;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
