\set ON_ERROR_STOP 1
\pset pager off

-- When Sift Aggregate runs a map-unnest with a derived sift_preagg above
-- lookup/semi-join child subplans, sift_agg_add_join_path() must only scale
-- the per-row work above extra_startup by preagg_scale, never the executed
-- child subplans' startup cost. Verify Startup Cost <= Total Cost and
-- Total Cost >= sum(child Total Costs) both with and without ORDER BY, and
-- verify exact parity against native PostgreSQL.

CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';

SET client_min_messages = warning;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE SCHEMA map_join_child_cost;
SET search_path TO map_join_child_cost, public;

CREATE TABLE mem1 (k1 int NOT NULL, ent_id int NOT NULL, pad text NOT NULL);
CREATE TABLE mem2 (k2 int NOT NULL, ent_id int NOT NULL, pad text NOT NULL);
CREATE TABLE maps (c1 int NOT NULL, mkey text NOT NULL, cat text NOT NULL);
CREATE TABLE facts (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    d date NOT NULL,
    c1 int NOT NULL,
    c2 text NOT NULL,
    c3 text NOT NULL,
    c4 text NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO mem1
SELECT CASE WHEN i <= 25 THEN 1 ELSE 2 + (i % 50) END,
       CASE WHEN i = 1 THEN 1 WHEN i <= 25 THEN 101 + ((i - 2) * 75) ELSE 1 + (i % 2000) END,
       repeat('x', 80)
FROM generate_series(1, 25000) i;

INSERT INTO mem2
SELECT CASE WHEN i <= 25 THEN 1 ELSE 2 + (i % 50) END,
       CASE WHEN i = 1 THEN 1 WHEN i <= 25 THEN 101 + ((i - 2) * 75) ELSE 1 + (i % 2000) END,
       repeat('y', 80)
FROM generate_series(1, 25000) i;

INSERT INTO maps
SELECT s, 'k' || k, 'cat_' || k
FROM generate_series(1, 3) s, generate_series(1, 4) k;
CREATE UNIQUE INDEX maps_pk ON maps (c1, mkey);

INSERT INTO facts
SELECT i::bigint,
       1 + ((i - 1) / 8000),
       date '2022-01-01' + (((i - 1) % 8000) * 1460 / 8000),
       1 + (i % 3),
       'a' || (i % 2),
       'b' || (i % 2),
       'c' || (i % 2),
       jsonb_build_object('m', jsonb_build_object(
           'k1', (5 + (i % 6))::float8,
           'k2', (4 + ((i + 1) % 7))::float8,
           'k3', (3 + ((i + 2) % 8))::float8,
           'k4', (5 + ((i + 3) % 6))::float8
       ))
FROM generate_series(1, 40000) i;

INSERT INTO facts
SELECT (40000 + i)::bigint,
       101 + ((i - 1) % 1900),
       date '2024-01-01' + ((i * 29) % 730),
       1 + (i % 3),
       'a' || (i % 3),
       'b' || (i % 2),
       'c' || (i % 2),
       jsonb_build_object('m', jsonb_build_object(
           'k1', (5 + (i % 6))::float8,
           'k2', (4 + ((i + 1) % 7))::float8,
           'k3', (3 + ((i + 2) % 8))::float8,
           'k4', (5 + ((i + 3) % 6))::float8
       ))
FROM generate_series(1, 22800) i;

CREATE INDEX facts_ent_d_idx ON facts (ent_id, d);
CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, d, c1, c2, c3, c4, doc)
    WITH (key_order = 'ent_id, d', paths = 'doc.m.* float8', preagg = 'off');
CREATE INDEX by_day_attrs ON facts USING sift_preagg (ent_id, d, c1, c2, c3, c4)
    WITH (base = col_idx, unnest = 'doc.m.*',
          measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
          granularity = granule);

ANALYZE mem1, mem2, maps, facts;

CREATE FUNCTION check_plan_cost(q text)
RETURNS TABLE(used_sift bool, derived_idx text, startup_le_total bool, total_ge_sum_children bool)
LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    sift_node jsonb;
    agg_startup numeric;
    agg_total numeric;
    sum_child_total numeric;
BEGIN
    EXECUTE 'EXPLAIN (COSTS' ||
            CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
            ', FORMAT JSON) ' || q INTO j;

    WITH RECURSIVE walk(n) AS (
        SELECT j -> 0 -> 'Plan'
        UNION ALL
        SELECT elem FROM walk, jsonb_array_elements(coalesce(n -> 'Plans', '[]'::jsonb)) elem
    )
    SELECT n INTO sift_node
    FROM walk
    WHERE n ->> 'Custom Plan Provider' = 'Sift Aggregate'
    LIMIT 1;

    IF sift_node IS NULL THEN
        RETURN QUERY SELECT false, '<none>'::text, false, false;
        RETURN;
    END IF;

    agg_startup := (sift_node ->> 'Startup Cost')::numeric;
    agg_total := (sift_node ->> 'Total Cost')::numeric;
    SELECT coalesce(sum((c ->> 'Total Cost')::numeric), 0)
    INTO sum_child_total
    FROM jsonb_array_elements(coalesce(sift_node -> 'Plans', '[]'::jsonb)) c;

    RETURN QUERY SELECT
        true,
        coalesce(sift_node ->> 'Derived Index', '<none>'),
        (agg_startup <= agg_total),
        (agg_total >= sum_child_total);
END $$;

-- 1. Unordered GROUP BY (previously produced Startup Cost > Total Cost)
SELECT * FROM check_plan_cost($q$
    SELECT coalesce(mp.cat, r.key) AS cat,
           avg((r.value #>> '{}')::float8) AS avg_val,
           count(DISTINCT f.id) AS n_rows,
           count(DISTINCT f.ent_id) AS n_ents
    FROM facts f
    CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS r(key, value)
    LEFT JOIN maps mp ON mp.c1 = f.c1 AND mp.mkey = r.key
    WHERE f.d >= date '2025-11-15' AND f.d <= date '2025-12-15'
      AND f.ent_id IN (
          SELECT ent_id FROM mem1 WHERE k1 = 1
          UNION
          SELECT ent_id FROM mem2 WHERE k2 = 1
      )
    GROUP BY 1
$q$);

-- 2. Ordered GROUP BY (ORDER BY fused into Sift Aggregate)
SELECT * FROM check_plan_cost($q$
    SELECT coalesce(mp.cat, r.key) AS cat,
           avg((r.value #>> '{}')::float8) AS avg_val,
           count(DISTINCT f.id) AS n_rows,
           count(DISTINCT f.ent_id) AS n_ents
    FROM facts f
    CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS r(key, value)
    LEFT JOIN maps mp ON mp.c1 = f.c1 AND mp.mkey = r.key
    WHERE f.d >= date '2025-11-15' AND f.d <= date '2025-12-15'
      AND f.ent_id IN (
          SELECT ent_id FROM mem1 WHERE k1 = 1
          UNION
          SELECT ent_id FROM mem2 WHERE k2 = 1
      )
    GROUP BY 1
    ORDER BY 1
$q$);

-- 3. Bidirectional EXCEPT ALL parity against native PostgreSQL
CREATE TEMP TABLE t_on AS
SELECT coalesce(mp.cat, r.key) AS cat,
       round(avg((r.value #>> '{}')::float8)::numeric, 10) AS avg_val,
       count(DISTINCT f.id) AS n_rows,
       count(DISTINCT f.ent_id) AS n_ents
FROM facts f
CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS r(key, value)
LEFT JOIN maps mp ON mp.c1 = f.c1 AND mp.mkey = r.key
WHERE f.d >= date '2025-11-15' AND f.d <= date '2025-12-15'
  AND f.ent_id IN (
      SELECT ent_id FROM mem1 WHERE k1 = 1
      UNION
      SELECT ent_id FROM mem2 WHERE k2 = 1
  )
GROUP BY 1;

SET sift.enable_agg = off;
CREATE TEMP TABLE t_off AS
SELECT coalesce(mp.cat, r.key) AS cat,
       round(avg((r.value #>> '{}')::float8)::numeric, 10) AS avg_val,
       count(DISTINCT f.id) AS n_rows,
       count(DISTINCT f.ent_id) AS n_ents
FROM facts f
CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS r(key, value)
LEFT JOIN maps mp ON mp.c1 = f.c1 AND mp.mkey = r.key
WHERE f.d >= date '2025-11-15' AND f.d <= date '2025-12-15'
  AND f.ent_id IN (
      SELECT ent_id FROM mem1 WHERE k1 = 1
      UNION
      SELECT ent_id FROM mem2 WHERE k2 = 1
  )
GROUP BY 1;
RESET sift.enable_agg;

SELECT count(*) AS parity_diffs FROM (
    (TABLE t_on EXCEPT ALL TABLE t_off)
    UNION ALL
    (TABLE t_off EXCEPT ALL TABLE t_on)
) d;

DROP TABLE t_on, t_off;
DROP SCHEMA map_join_child_cost CASCADE;
RESET search_path;
RESET client_min_messages;
RESET sift.progress_notices;
RESET jit;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
DROP EXTENSION pg_sift;
