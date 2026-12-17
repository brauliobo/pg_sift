-- Verify L0 href slab resolution prunes unused TOASTed columns, pins each
-- unique heap block once across sorted refs, and shares L0 resolution across
-- multi-arm two-level aggregate cohorts.

SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';

DROP SCHEMA IF EXISTS l0_href_prune_pin CASCADE;
CREATE SCHEMA l0_href_prune_pin;
SET search_path = l0_href_prune_pin, public;

CREATE TABLE facts (
  id bigint PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  inactive timestamp,
  payload text NOT NULL,
  metrics jsonb NOT NULL,
  items jsonb NOT NULL
);
ALTER TABLE facts ALTER COLUMN payload SET STORAGE EXTERNAL;

INSERT INTO facts
SELECT
  i,
  1 + (i % 16),
  date '2025-07-01' + (i % 31),
  NULL,
  'p' || (i % 10),
  jsonb_build_object('m0', (6.0 + (i % 5))::float8, 'm1', 8.0::float8),
  jsonb_build_array(
    jsonb_build_object('cat', 'c' || (i % 4), 'val', (1 + (i % 5))::float8),
    jsonb_build_object('cat', 'c' || ((i + 1) % 4), 'val', (2 + (i % 5))::float8)
  )
FROM generate_series(1, 16384) i;

CREATE INDEX facts_col ON facts
  USING sift_col (id, entity_id, event_date, inactive, payload, metrics, items)
  WITH (
    key_order = 'entity_id, event_date',
    paths = 'metrics.* float8, items[]{cat text, val float8}',
    preagg = 'rollup(items[].cat)',
    buckets = 'items[].val: [2.0, 4.0]'
  );

VACUUM (FREEZE, ANALYZE) facts;

-- Insert 1,500 fresh rows into the L0 href slab with large EXTERNAL payload.
INSERT INTO facts
SELECT
  100000 + i,
  1 + (i % 16),
  date '2025-08-01' + (i % 28),
  NULL,
  md5(i::text) || repeat('x', 3000),
  jsonb_build_object('m0', (7.0 + (i % 4))::float8, 'm1', 8.0::float8),
  jsonb_build_array(
    jsonb_build_object('cat', 'c' || (i % 4), 'val', (1 + (i % 5))::float8),
    jsonb_build_object('cat', 'c' || ((i + 1) % 4), 'val', (2 + (i % 5))::float8)
  )
FROM generate_series(1, 1500) i;

-- Query 1: map unnest over metrics (payload unreferenced).
CREATE FUNCTION pg_temp.q_map() RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
  SELECT $q$
    WITH w1 AS (
      SELECT 'p1'::text AS win, e.key AS k,
             round(avg(CAST((e.value #>> '{}') AS float8))::numeric, 6) AS avg_val,
             count(DISTINCT f.id) AS fact_cnt
      FROM facts f
      CROSS JOIN LATERAL jsonb_each(f.metrics) AS e(key, value)
      WHERE f.inactive IS NULL AND f.entity_id BETWEEN 1 AND 8
        AND f.event_date BETWEEN '2025-08-01' AND '2025-08-31'
      GROUP BY e.key
    ),
    w0 AS (
      SELECT 'p0'::text AS win, e.key AS k,
             round(avg(CAST((e.value #>> '{}') AS float8))::numeric, 6) AS avg_val,
             count(DISTINCT f.id) AS fact_cnt
      FROM facts f
      CROSS JOIN LATERAL jsonb_each(f.metrics) AS e(key, value)
      WHERE f.inactive IS NULL AND f.entity_id BETWEEN 1 AND 8
        AND f.event_date BETWEEN '2025-07-01' AND '2025-07-31'
      GROUP BY e.key
    )
    SELECT * FROM w1 UNION ALL SELECT * FROM w0
  $q$;
$fn$;

-- Query 2: 3-arm Sift Two-Level Aggregate cohort sharing the same scan over items (payload unreferenced).
CREATE FUNCTION pg_temp.q_multi() RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
  SELECT $q$
    SELECT s.arm, s.cat, count(*) FILTER (WHERE s.favg >= 4.0) AS hi_cnt, count(*) AS tot_cnt
    FROM (
      SELECT 1 AS arm, f.id, it.cat, avg(it.val) AS favg
      FROM facts f CROSS JOIN LATERAL jsonb_to_recordset(f.items) it(cat text, val float8)
      WHERE f.inactive IS NULL AND f.entity_id BETWEEN 1 AND 8
      GROUP BY f.id, it.cat
      UNION ALL
      SELECT 2 AS arm, f.id, it.cat, avg(it.val) AS favg
      FROM facts f CROSS JOIN LATERAL jsonb_to_recordset(f.items) it(cat text, val float8)
      WHERE f.inactive IS NULL AND f.entity_id BETWEEN 1 AND 8
      GROUP BY f.id, it.cat
      UNION ALL
      SELECT 3 AS arm, f.id, it.cat, avg(it.val) AS favg
      FROM facts f CROSS JOIN LATERAL jsonb_to_recordset(f.items) it(cat text, val float8)
      WHERE f.inactive IS NULL AND f.entity_id BETWEEN 1 AND 8
      GROUP BY f.id, it.cat
    ) s
    GROUP BY s.arm, s.cat
    ORDER BY s.arm, s.cat
  $q$;
$fn$;

-- Parity checks against stock PostgreSQL.
BEGIN ISOLATION LEVEL REPEATABLE READ;
DO $$
DECLARE
  d bigint;
  q text;
BEGIN
  FOREACH q IN ARRAY ARRAY[pg_temp.q_map(), pg_temp.q_multi()] LOOP
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE ref_out AS ' || q;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE sift_out AS ' || q;
    SELECT count(*) INTO d FROM (
      (TABLE ref_out EXCEPT ALL TABLE sift_out)
      UNION ALL
      (TABLE sift_out EXCEPT ALL TABLE ref_out)
    ) x;
    IF d <> 0 THEN
      RAISE EXCEPTION 'parity mismatch: % rows differ', d;
    END IF;
    DROP TABLE ref_out, sift_out;
  END LOOP;
END$$;
COMMIT;

-- Measure heap and unused TOAST block fetches for both queries.
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
DO $$
DECLARE
  heap_oid  regclass := 'facts'::regclass;
  toast_oid oid;
  tidx_oid  oid;
  uniq_blks bigint;
  l0s       int;
  explain_prefix text := CASE WHEN current_setting('server_version_num')::int >= 180000
    THEN 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, SIFT, FORMAT JSON) '
    ELSE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' END;
  h0 bigint; h1 bigint;
  t0 bigint := 0; t1 bigint := 0;
  ti0 bigint := 0; ti1 bigint := 0;
  j jsonb;
  sift_nodes int;
  qname text;
  q text;
  hblks bigint;
  tblks bigint;
BEGIN
  SELECT reltoastrelid INTO toast_oid FROM pg_class WHERE oid = heap_oid;
  SELECT indexrelid INTO tidx_oid FROM pg_index WHERE indrelid = toast_oid LIMIT 1;
  SELECT l0_slabs INTO l0s FROM sift.status() WHERE relation = 'facts_col'::regclass;
  SELECT count(DISTINCT (ctid::text::point)[0]::bigint) INTO uniq_blks
  FROM facts WHERE id > 100000;

  IF l0s < 1 THEN
    RAISE EXCEPTION 'expected l0_slabs >= 1, got %', l0s;
  END IF;

  FOR qname, q IN
    SELECT * FROM (VALUES ('map', pg_temp.q_map()), ('multi', pg_temp.q_multi())) v(n, sql)
  LOOP
    -- Warm up relcache/plan/buffers
    EXECUTE explain_prefix || q INTO j;

    h0 := pg_stat_get_xact_blocks_fetched(heap_oid);
    IF toast_oid <> 0 THEN t0 := pg_stat_get_xact_blocks_fetched(toast_oid); END IF;
    IF tidx_oid IS NOT NULL THEN ti0 := pg_stat_get_xact_blocks_fetched(tidx_oid); END IF;

    EXECUTE explain_prefix || q INTO j;

    h1 := pg_stat_get_xact_blocks_fetched(heap_oid);
    IF toast_oid <> 0 THEN t1 := pg_stat_get_xact_blocks_fetched(toast_oid); END IF;
    IF tidx_oid IS NOT NULL THEN ti1 := pg_stat_get_xact_blocks_fetched(tidx_oid); END IF;

    WITH RECURSIVE nodes(n) AS (
      SELECT j->0->'Plan'
      UNION ALL
      SELECT elem FROM nodes, LATERAL jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT count(*) INTO sift_nodes
    FROM nodes WHERE n->>'Custom Plan Provider' LIKE 'Sift%';
    IF sift_nodes < 1 THEN
      RAISE EXCEPTION '% did not use Sift plan', qname;
    END IF;

    hblks := h1 - h0;
    tblks := (t1 - t0) + (ti1 - ti0);

    IF tblks <> 0 THEN
      RAISE EXCEPTION '% touched % unused TOAST blocks (expected 0)', qname, tblks;
    END IF;
    IF qname = 'multi' AND hblks > uniq_blks * 4 + 4 THEN
      RAISE EXCEPTION '% touched % heap blocks (expected <= % for 3-arm shared L0 scan over % unique blocks)',
        qname, hblks, uniq_blks * 4 + 4, uniq_blks;
    END IF;
    IF qname = 'map' AND hblks > uniq_blks * 2 + 4 THEN
      RAISE EXCEPTION '% touched % heap blocks (expected <= % for 2-CTE L0 scan over % unique blocks)',
        qname, hblks, uniq_blks * 2 + 4, uniq_blks;
    END IF;
  END LOOP;
END$$;
COMMIT;

SELECT 'ok' AS status;

DROP SCHEMA l0_href_prune_pin CASCADE;
DROP EXTENSION pg_sift;
