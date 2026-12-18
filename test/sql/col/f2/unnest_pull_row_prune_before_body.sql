-- Sparse unnest pull pruning: when zone maps admit every granule but combined row predicates
-- leave surviving rows in only one granule (or none), the pull must prune rows before decoding
-- TIDs, array layouts, and parent/child granule bodies, and carry the pruned row bitmap into
-- parent-column decoding while preserving poison rows for surviving base rows.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.enable_scan = on;
SET sift.enable_col_scan = on;
SET jit = off;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

CREATE UNLOGGED TABLE pull_prune_events (
  id int PRIMARY KEY,
  group_id int NOT NULL,
  event_day date NOT NULL,
  payload text NOT NULL,
  metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

-- 32,768 rows across 8 granules: 64 matching rows in granule 0 (including a variant-exception
-- row at id=5 that must fall back to the heap), 0 matching rows in granules 1..7 (which contain
-- non-object JSONB rows on non-matching rows that would raise if not pruned). The JSON null of
-- id=5 is PostgreSQL 18+ only: PostgreSQL 17 raises casting it to float8, sift or not.
INSERT INTO pull_prune_events
SELECT i,
       CASE
         WHEN i < 64 THEN 1
         WHEN i >= 4096 AND (i % 64) = 0 THEN 2
         ELSE 1 + (i % 64)
       END AS group_id,
       CASE
         WHEN i < 64 THEN date '2024-06-15'
         WHEN (i % 64) = 0 THEN date '2024-01-01' + ((i * 7) % 100)
         ELSE date '2024-01-01' + ((i * 17) % 730)
       END AS event_day,
       md5(i::text) || md5((i * 31)::text) || md5((i * 97)::text),
       CASE
         WHEN i = 5 AND current_setting('server_version_num')::int >= 180000 THEN '{"k1": null, "k2": 2.0, "k3": 3.0}'::jsonb
         WHEN i >= 4096 AND (i % 4096) = 7 THEN '"not_an_object"'::jsonb
         ELSE jsonb_build_object(
           'k1', ((i % 10) + 1)::float8,
           'k2', ((i % 7) + 1)::float8,
           'k3', ((i % 5) + 1)::float8
         )
       END
FROM generate_series(0, 32767) i;

-- Guarantee granules 1..7 contain group_id=1 (on another day) and event_day in {2024-06-15, 2024-06-16}
-- (on another group) so zone maps admit all 8 granules while 0 rows survive in granules 1..7.
UPDATE pull_prune_events SET group_id = 1, event_day = date '2024-02-01'
 WHERE id >= 4096 AND (id % 4096) = 1;
UPDATE pull_prune_events SET group_id = 3, event_day = date '2024-06-15'
 WHERE id >= 4096 AND (id % 4096) = 2;
UPDATE pull_prune_events SET group_id = 4, event_day = date '2024-06-16'
 WHERE (id % 4096) = 3;

VACUUM (FREEZE, ANALYZE) pull_prune_events;

CREATE INDEX pull_prune_events_col ON pull_prune_events
  USING sift_col (id, group_id, event_day, payload, metrics)
  WITH (key_order = 'id',
        paths = 'metrics.* float8',
        preagg = 'off');

CREATE TEMP TABLE pull_prune_results (
  tag text PRIMARY KEY,
  provider text,
  nrows int,
  diff_ab int,
  diff_ba int,
  grans_scanned int,
  sift_touches int
);

CREATE PROCEDURE pg_temp.measure_pull_prune(p_tag text, p_sql text) LANGUAGE plpgsql AS $$
DECLARE
  j_on jsonb;
  j_off jsonb;
  p_on jsonb;
  p_off jsonb;
  g jsonb;
  v_ab int;
  v_ba int;
  v_n int;
BEGIN
  PERFORM set_config('sift.enable_agg', 'off', true);
  PERFORM set_config('sift.enable_scan', 'off', true);
  PERFORM set_config('sift.enable_col_scan', 'off', true);
  EXECUTE 'CREATE TEMP TABLE pg_res AS ' || p_sql;
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || p_sql INTO j_off;
  p_off := j_off->0->'Plan';
  IF jsonb_path_exists(p_off, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name"=="pull_prune_events_col")') THEN
    RAISE EXCEPTION '% reference unexpectedly used sift', p_tag;
  END IF;

  PERFORM set_config('sift.enable_col_scan', 'on', true);
  PERFORM set_config('sift.enable_scan', 'on', true);
  PERFORM set_config('sift.enable_agg', 'on', true);
  EXECUTE 'CREATE TEMP TABLE sift_res AS ' || p_sql;
  -- PostgreSQL 17 has no extension EXPLAIN options: the granule counts are PostgreSQL 18+ only
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON'
    || CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END
    || ') ' || p_sql INTO j_on;
  p_on := j_on->0->'Plan';

  SELECT count(*) INTO v_ab FROM (TABLE sift_res EXCEPT ALL TABLE pg_res) d;
  SELECT count(*) INTO v_ba FROM (TABLE pg_res EXCEPT ALL TABLE sift_res) d;
  SELECT count(*) INTO v_n FROM sift_res;
  DROP TABLE sift_res, pg_res;

  SELECT elem#>'{Sift,Granules}' INTO g
  FROM jsonb_path_query(p_on, 'strict $.** ? (exists(@."Custom Plan Provider"))') elem
  LIMIT 1;

  INSERT INTO pull_prune_results VALUES (
    p_tag,
    coalesce(
      (SELECT elem->>'Custom Plan Provider'
       FROM jsonb_path_query(p_on, 'strict $.** ? (exists(@."Custom Plan Provider"))') elem LIMIT 1),
      p_on->>'Node Type'
    ),
    v_n, v_ab, v_ba,
    CASE WHEN current_setting('server_version_num')::int >= 180000 THEN coalesce((g->>'Scanned')::int, 0) END,
    coalesce((p_on->>'Shared Hit Blocks')::int, 0) + coalesce((p_on->>'Shared Read Blocks')::int, 0)
  );
END$$;

SET enable_indexscan = off;
SET enable_bitmapscan = off;

-- 1. Sparse single-granule match (surviving variant-exception row at id=5; non-object rows in granules 1..7)
CALL pg_temp.measure_pull_prune('sparse_one_granule', $q$
SELECT r.key,
       count(*) AS cnt,
       round(avg((r.value)::float8)::numeric, 6) AS avg_val,
       count(DISTINCT e.payload) AS n_payloads
FROM pull_prune_events e
CROSS JOIN LATERAL jsonb_each(e.metrics) r(key, value)
WHERE e.group_id = 1
  AND e.event_day = date '2024-06-15'
  AND r.key IN ('k1', 'k2', 'k3')
GROUP BY 1
ORDER BY 1
$q$);

-- 2. Zero-survivor match across all 8 zone-admitted granules
CALL pg_temp.measure_pull_prune('sparse_zero_rows', $q$
SELECT r.key,
       count(*) AS cnt,
       round(avg((r.value)::float8)::numeric, 6) AS avg_val,
       count(DISTINCT e.payload) AS n_payloads
FROM pull_prune_events e
CROSS JOIN LATERAL jsonb_each(e.metrics) r(key, value)
WHERE e.group_id = 1
  AND e.event_day = date '2024-06-16'
  AND r.key IN ('k1', 'k2', 'k3')
GROUP BY 1
ORDER BY 1
$q$);

-- 3. Dense all-granules match (baseline for body-touch ratio)
CALL pg_temp.measure_pull_prune('dense_all_granules', $q$
SELECT r.key,
       count(*) AS cnt,
       round(avg((r.value)::float8)::numeric, 6) AS avg_val,
       count(DISTINCT e.payload) AS n_payloads
FROM pull_prune_events e
CROSS JOIN LATERAL jsonb_each(e.metrics) r(key, value)
WHERE e.group_id = 1
  AND r.key IN ('k1', 'k2', 'k3')
GROUP BY 1
ORDER BY 1
$q$);

RESET enable_indexscan;
RESET enable_bitmapscan;

-- Parity and Sift Aggregate plan checks
SELECT tag, provider, nrows, diff_ab = 0 AND diff_ba = 0 AS parity_ok, grans_scanned IS NULL OR grans_scanned >= 8 AS all_grans_considered
FROM pull_prune_results
ORDER BY tag;

-- Work-counter checks: sparse and zero-row pulls skip body chunks on empty granules
SELECT
  (SELECT sift_touches FROM pull_prune_results WHERE tag = 'sparse_one_granule') * 100
    <= (SELECT sift_touches FROM pull_prune_results WHERE tag = 'dense_all_granules') * 45
    AS sparse_skips_bodies,
  (SELECT sift_touches FROM pull_prune_results WHERE tag = 'sparse_zero_rows') * 100
    <= (SELECT sift_touches FROM pull_prune_results WHERE tag = 'dense_all_granules') * 35
    AS zero_skips_bodies;

DROP PROCEDURE pg_temp.measure_pull_prune(text, text);
DROP TABLE pull_prune_results;
DROP TABLE pull_prune_events;
