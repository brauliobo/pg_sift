-- Verify L0 href slab representation and projection pruning across aborted/live
-- heap reuse, unused TOASTed columns, two pull-sink projections, direct scan,
-- and scope overlay caching before and after L0 flush.

SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET jit = off;
SET TimeZone = 'UTC';
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';

DROP SCHEMA IF EXISTS l0_href_aborted_proj CASCADE;
CREATE SCHEMA l0_href_aborted_proj;
SET search_path = l0_href_aborted_proj, public;

CREATE TABLE key_sets (
  foreign_id int NOT NULL,
  set_id     int NOT NULL,
  deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX key_sets_active ON key_sets (foreign_id, set_id) WHERE deleted_at IS NULL;
INSERT INTO key_sets SELECT e, 1 + (e % 4), NULL FROM generate_series(1, 16) e;

CREATE TABLE facts (
  id         bigint PRIMARY KEY,
  foreign_id int NOT NULL,
  event_date date NOT NULL,
  deleted_at timestamptz,
  kind       text NOT NULL,
  value_num  float8 NOT NULL,
  body       text NOT NULL,
  metrics    jsonb NOT NULL,
  items      jsonb NOT NULL
) WITH (autovacuum_enabled = false);
ALTER TABLE facts ALTER COLUMN body SET STORAGE EXTERNAL;

INSERT INTO facts
SELECT
  i,
  1 + (i % 16),
  date '2025-07-01' + (i % 31),
  NULL,
  'k' || (i % 4),
  (i % 20)::float8,
  'b' || (i % 8),
  jsonb_build_object('m0', (6.0 + (i % 5))::float8, 'm1', 8.0::float8),
  jsonb_build_array(
    jsonb_build_object('kind', 'c' || (i % 4), 'val', (1 + (i % 5))::float8),
    jsonb_build_object('kind', 'c' || ((i + 1) % 4), 'val', (2 + (i % 5))::float8)
  )
FROM generate_series(1, 8192) i;

CREATE INDEX facts_col ON facts
  USING sift_col (id, foreign_id, event_date, deleted_at, kind, value_num, body, metrics, items)
  WITH (
    key_order = 'foreign_id, event_date',
    paths = 'metrics.* float8, items[]{kind text, val float8}',
    scope = 'set_id: foreign_id -> key_sets(foreign_id, set_id)',
    track_changes = 'ctid'
  );

VACUUM (FREEZE, ANALYZE) facts, key_sets;

-- Populate L0 href slab with interleaved live and aborted inserts sharing heap
-- blocks and reused line pointers, plus large EXTERNAL body values.
INSERT INTO facts
SELECT
  100000 + i,
  1 + (i % 16),
  date '2025-08-01' + (i % 28),
  NULL,
  'k' || (i % 4),
  (10 + (i % 15))::float8,
  md5(i::text) || repeat('x', 3000),
  jsonb_build_object('m0', (7.0 + (i % 4))::float8, 'm1', 9.0::float8),
  jsonb_build_array(
    jsonb_build_object('kind', 'c' || (i % 4), 'val', (1 + (i % 5))::float8),
    jsonb_build_object('kind', 'c' || ((i + 1) % 4), 'val', (2 + (i % 5))::float8)
  )
FROM generate_series(1, 200) i;

-- Aborted batch interleaved on the same heap pages.
BEGIN;
INSERT INTO facts
SELECT
  200000 + i,
  1 + (i % 16),
  date '2025-08-01' + (i % 28),
  NULL,
  'k' || (i % 4),
  999.0::float8,
  md5((200000 + i)::text) || repeat('y', 3000),
  jsonb_build_object('m0', 999.0::float8, 'm1', 999.0::float8),
  jsonb_build_array(jsonb_build_object('kind', 'bad', 'val', 999.0::float8))
FROM generate_series(1, 200) i;
ROLLBACK;

-- Savepoint-aborted update + subsequent live inserts reusing heap space.
BEGIN;
SAVEPOINT sp1;
INSERT INTO facts
SELECT
  300000 + i,
  1 + (i % 16),
  date '2025-08-05',
  NULL,
  'k0',
  777.0::float8,
  md5((300000 + i)::text) || repeat('z', 3000),
  jsonb_build_object('m0', 777.0::float8, 'm1', 777.0::float8),
  jsonb_build_array(jsonb_build_object('kind', 'bad', 'val', 777.0::float8))
FROM generate_series(1, 100) i;
ROLLBACK TO SAVEPOINT sp1;
INSERT INTO facts
SELECT
  100200 + i,
  1 + (i % 16),
  date '2025-08-01' + (i % 28),
  NULL,
  'k' || (i % 4),
  (20 + (i % 15))::float8,
  md5((100200 + i)::text) || repeat('w', 3000),
  jsonb_build_object('m0', (8.0 + (i % 4))::float8, 'm1', 10.0::float8),
  jsonb_build_array(
    jsonb_build_object('kind', 'c' || (i % 4), 'val', (2 + (i % 4))::float8),
    jsonb_build_object('kind', 'c' || ((i + 1) % 4), 'val', (3 + (i % 4))::float8)
  )
FROM generate_series(1, 200) i;
COMMIT;

-- Projection 1: map unnest over metrics (body and items unreferenced).
CREATE FUNCTION pg_temp.q_proj_metrics() RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
  SELECT $q$
    SELECT e.key AS k,
           round(avg(CAST((e.value #>> '{}') AS float8))::numeric, 6) AS avg_val,
           count(DISTINCT f.id) AS fact_cnt
    FROM facts f
    CROSS JOIN LATERAL jsonb_each(f.metrics) AS e(key, value)
    WHERE f.deleted_at IS NULL AND f.foreign_id BETWEEN 1 AND 8
      AND f.event_date BETWEEN '2025-08-01' AND '2025-08-31'
    GROUP BY e.key
    ORDER BY e.key
  $q$;
$fn$;

-- Projection 2: 2-arm two-level aggregate over items (body and metrics unreferenced).
CREATE FUNCTION pg_temp.q_proj_items() RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
  SELECT $q$
    SELECT s.arm, s.kind, count(*) FILTER (WHERE s.favg >= 3.0) AS hi_cnt, count(*) AS tot_cnt
    FROM (
      SELECT 1 AS arm, f.id, it.kind, avg(it.val) AS favg
      FROM facts f CROSS JOIN LATERAL jsonb_to_recordset(f.items) it(kind text, val float8)
      WHERE f.deleted_at IS NULL AND f.foreign_id BETWEEN 1 AND 8
      GROUP BY f.id, it.kind
      UNION ALL
      SELECT 2 AS arm, f.id, it.kind, avg(it.val) AS favg
      FROM facts f CROSS JOIN LATERAL jsonb_to_recordset(f.items) it(kind text, val float8)
      WHERE f.deleted_at IS NULL AND f.foreign_id BETWEEN 1 AND 8
      GROUP BY f.id, it.kind
    ) s
    GROUP BY s.arm, s.kind
    ORDER BY s.arm, s.kind
  $q$;
$fn$;

-- Scope overlay query exercising over_delta.c and its slab cache.
CREATE FUNCTION pg_temp.q_scope_overlay() RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
  SELECT $q$
    SELECT f.kind, count(*) AS n, round(sum(f.value_num)::numeric, 4) AS total
    FROM facts f
    JOIN key_sets ks ON ks.foreign_id = f.foreign_id
    WHERE ks.set_id = 1 AND ks.deleted_at IS NULL AND f.deleted_at IS NULL
    GROUP BY f.kind
    ORDER BY f.kind
  $q$;
$fn$;

-- Direct scan exercising scan.c -> sift_l0_slab_read_cols.
CREATE FUNCTION pg_temp.q_scan() RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
  SELECT $q$
    SELECT f.id, f.kind, f.value_num
    FROM facts f
    WHERE f.deleted_at IS NULL AND f.foreign_id = 1 AND f.event_date >= date '2025-08-01'
    ORDER BY f.id
  $q$;
$fn$;

CREATE FUNCTION pg_temp.verify_phase(phase text, expect_l0 boolean) RETURNS void LANGUAGE plpgsql AS $$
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
  d bigint;
BEGIN
  SELECT reltoastrelid INTO toast_oid FROM pg_class WHERE oid = heap_oid;
  SELECT indexrelid INTO tidx_oid FROM pg_index WHERE indrelid = toast_oid LIMIT 1;
  SELECT l0_slabs INTO l0s FROM sift.status() WHERE relation = 'facts_col'::regclass;
  SELECT count(DISTINCT (ctid::text::point)[0]::bigint) INTO uniq_blks
  FROM facts WHERE id > 100000;

  IF expect_l0 AND l0s < 1 THEN
    RAISE EXCEPTION '%: expected l0_slabs >= 1, got %', phase, l0s;
  END IF;
  IF NOT expect_l0 AND l0s <> 0 THEN
    RAISE EXCEPTION '%: expected l0_slabs = 0 after flush, got %', phase, l0s;
  END IF;

  FOR qname, q IN
    SELECT * FROM (VALUES
      ('proj_metrics', pg_temp.q_proj_metrics()),
      ('proj_items',   pg_temp.q_proj_items()),
      ('scope_overlay', pg_temp.q_scope_overlay()),
      ('scan',         pg_temp.q_scan())
    ) v(n, sql)
  LOOP
    -- Bidirectional EXCEPT ALL parity against stock PostgreSQL.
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
      RAISE EXCEPTION '%/% parity mismatch: % rows differ', phase, qname, d;
    END IF;
    DROP TABLE ref_out, sift_out;

    -- Warm up (and populate scope slab cache on first scope_overlay run).
    IF qname = 'scan' THEN
      SET LOCAL enable_seqscan = off;
      SET LOCAL enable_bitmapscan = off;
    END IF;
    EXECUTE explain_prefix || q INTO j;

    h0 := pg_stat_get_xact_blocks_fetched(heap_oid);
    IF toast_oid <> 0 THEN t0 := pg_stat_get_xact_blocks_fetched(toast_oid); END IF;
    IF tidx_oid IS NOT NULL THEN ti0 := pg_stat_get_xact_blocks_fetched(tidx_oid); END IF;

    EXECUTE explain_prefix || q INTO j;

    h1 := pg_stat_get_xact_blocks_fetched(heap_oid);
    IF toast_oid <> 0 THEN t1 := pg_stat_get_xact_blocks_fetched(toast_oid); END IF;
    IF tidx_oid IS NOT NULL THEN ti1 := pg_stat_get_xact_blocks_fetched(tidx_oid); END IF;
    IF qname = 'scan' THEN
      SET LOCAL enable_seqscan = on;
      SET LOCAL enable_bitmapscan = on;
    END IF;

    WITH RECURSIVE nodes(n) AS (
      SELECT j->0->'Plan'
      UNION ALL
      SELECT elem FROM nodes, LATERAL jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT count(*) INTO sift_nodes
    FROM nodes WHERE n->>'Custom Plan Provider' LIKE 'Sift%' OR n->>'Index Name' = 'facts_col';
    IF sift_nodes < 1 THEN
      RAISE EXCEPTION '%/% did not use Sift plan', phase, qname;
    END IF;

    hblks := h1 - h0;
    tblks := (t1 - t0) + (ti1 - ti0);

    IF qname <> 'scope_overlay' AND tblks <> 0 THEN
      RAISE EXCEPTION '%/% touched % unused TOAST blocks (expected 0)', phase, qname, tblks;
    END IF;
    IF hblks > uniq_blks * 4 + 8 THEN
      RAISE EXCEPTION '%/% touched % heap blocks (expected <= % for % unique blocks)',
        phase, qname, hblks, uniq_blks * 4 + 8, uniq_blks;
    END IF;
  END LOOP;
END$$;

-- Phase 1: before L0 flush (href slab active, including scope slab cache hit on 2nd run).
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT pg_temp.verify_phase('before_flush', true);
COMMIT;

-- Flush L0 slabs into columnar parts.
SELECT NOT busy AS flushed FROM sift.maintain('facts_col');

-- Phase 2: after L0 flush (all rows in columnar parts, zero unused TOAST fetches).
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT pg_temp.verify_phase('after_flush', false);
COMMIT;

SELECT 'ok' AS status;

DROP SCHEMA l0_href_aborted_proj CASCADE;
DROP EXTENSION pg_sift;
