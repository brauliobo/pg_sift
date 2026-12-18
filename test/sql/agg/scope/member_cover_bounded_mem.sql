-- Scope member-cover verification: bounded proof memory on duplicate witnesses,
-- subset vs exact-equality rules, nlive = 0, and single ExprState bind across rescans.
\pset format unaligned
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE mc_groups (
  group_id int NOT NULL,
  entity_id int NOT NULL,
  PRIMARY KEY (group_id, entity_id)
);
INSERT INTO mc_groups SELECT 10, i FROM generate_series(1, 4) i;
INSERT INTO mc_groups SELECT 99, i FROM generate_series(1, 4) i;

CREATE TABLE mc_items (
  entity_id int PRIMARY KEY,
  tag int NOT NULL
);
INSERT INTO mc_items SELECT i, 1 FROM generate_series(1, 4) i;

CREATE TABLE mc_witness_dup (
  seq int NOT NULL,
  entity_id int NOT NULL
);
-- 200k duplicate witnesses over 4 live keys: proof memory must stay bounded by the live keys, not by the witness count.
INSERT INTO mc_witness_dup SELECT i, 1 + (i % 4) FROM generate_series(1, 200000) i;

CREATE TABLE mc_witness_nulls (
  seq int NOT NULL,
  entity_id int
);
INSERT INTO mc_witness_nulls VALUES (1, 1), (2, 2), (3, NULL), (4, 3), (5, 4), (6, NULL);

CREATE TABLE mc_witness_short (
  seq int NOT NULL,
  entity_id int NOT NULL
);
INSERT INTO mc_witness_short SELECT i, 1 + (i % 3) FROM generate_series(1, 20) i;

CREATE TABLE mc_facts (
  fact_id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  metrics jsonb NOT NULL
);
INSERT INTO mc_facts
  SELECT i, 1 + ((i - 1) % 4), DATE '2024-01-01' + ((i - 1) % 180),
         jsonb_build_object('overall', (i % 5) * 2)
  FROM generate_series(1, 8192) i;

VACUUM (FREEZE, ANALYZE) mc_groups, mc_items, mc_witness_dup, mc_witness_nulls, mc_witness_short, mc_facts;

CREATE INDEX mc_groups_log ON mc_groups USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');
CREATE INDEX mc_facts_col ON mc_facts USING sift_col (fact_id, entity_id, event_date, metrics)
  WITH (key_order = 'entity_id, event_date', paths = 'metrics.* float8', preagg = 'off');
CREATE INDEX mc_facts_scope ON mc_facts USING sift_scope (entity_id, event_date)
  WITH (base = 'mc_facts_col', pairs = 'mc_groups(entity_id, group_id) using mc_groups_pkey', measures = 'metrics.*');
-- Empty group 99 after index build and refresh scope so dirty_members = 0 while live_key_members returns nlive = 0.
DELETE FROM mc_groups WHERE group_id = 99;
VACUUM mc_facts;

-- Probe ExecutorState + scope open memory at first and last witness row (still inside ExecProcNode).
CREATE FUNCTION mc_probe_witness(seq int, last_seq int) RETURNS boolean LANGUAGE plpgsql VOLATILE AS $$
DECLARE
  b bigint;
BEGIN
  IF seq = 1 OR seq = last_seq THEN
    SELECT coalesce(sum(used_bytes), 0) INTO b
      FROM pg_backend_memory_contexts
      WHERE name IN ('ExecutorState', 'sift agg scope open');
    IF seq = 1 THEN
      PERFORM set_config('mc_test.mem_first', b::text, true);
    ELSE
      PERFORM set_config('mc_test.mem_last', b::text, true);
    END IF;
  END IF;
  RETURN true;
END $$;

CREATE FUNCTION mc_check(p_sql text, p_expect_stored boolean) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  pg18 boolean := current_setting('server_version_num')::int >= 180000;
  j jsonb;
  p jsonb;
  d int;
  src text;
  stored int;
  raw_g int := 0;
BEGIN
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE mc_want AS ' || p_sql;

  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON' ||
    CASE WHEN pg18 THEN ', SIFT' ELSE '' END ||
    ') CREATE TEMP TABLE mc_got AS ' || p_sql INTO j;

  SELECT count(*) INTO d FROM (
    (TABLE mc_want EXCEPT ALL TABLE mc_got)
    UNION ALL
    (TABLE mc_got EXCEPT ALL TABLE mc_want)
  ) delta;
  DROP TABLE mc_want, mc_got;

  IF d <> 0 THEN
    RETURN format('DIFF=%s', d);
  END IF;

  p := j #> '{0,Plan}';
  SELECT string_agg(DISTINCT v #>> '{}', ',') INTO src
    FROM jsonb_path_query(p, 'strict $.**."Scope Source"') v;
  stored := coalesce((SELECT sum((v #>> '{}')::int)
    FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') v), 0);
  IF pg18 THEN
    raw_g := coalesce((SELECT sum((v #>> '{}')::int)
      FROM jsonb_path_query(p, 'strict $.**.Sift.Granules.Scanned') v), 0);
  END IF;

  IF p_expect_stored THEN
    IF src IS DISTINCT FROM 'Stored summary' OR stored < 1 OR (pg18 AND raw_g > 0) THEN
      RETURN format('BAD_STORED src=%s stored=%s raw=%s', coalesce(src, 'none'), stored, raw_g);
    END IF;
  ELSE
    IF src IS DISTINCT FROM 'Join' THEN
      RETURN format('BAD_FALLBACK src=%s stored=%s', coalesce(src, 'none'), stored);
    END IF;
  END IF;
  RETURN 'ok';
END $$;

-- 1. Low work_mem + 200k duplicate witnesses: proof memory must stay bounded (< 64 kB).
CREATE FUNCTION mc_check_dup_mem() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  res text;
  m0 bigint;
  m1 bigint;
  delta bigint;
  q text := $q$
    SELECT count(*), avg((f.metrics->>'overall')::float8)
    FROM mc_facts f
    WHERE f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-05-01'
      AND f.entity_id IN (SELECT entity_id FROM mc_groups WHERE group_id = 10)
      AND f.entity_id IN (SELECT entity_id FROM mc_witness_dup WHERE mc_probe_witness(seq, 200000))
  $q$;
BEGIN
  SET LOCAL work_mem = '64kB';
  PERFORM set_config('mc_test.mem_first', '0', true);
  PERFORM set_config('mc_test.mem_last', '0', true);
  res := mc_check(q, true);
  IF res <> 'ok' THEN
    RETURN res;
  END IF;
  m0 := current_setting('mc_test.mem_first')::bigint;
  m1 := current_setting('mc_test.mem_last')::bigint;
  delta := m1 - m0;
  IF m0 = 0 OR m1 = 0 THEN
    RETURN format('PROBE_MISSED m0=%s m1=%s', m0, m1);
  END IF;
  IF delta >= 65536 THEN
    RETURN format('PROOF_MEM_GROWTH delta=%s', delta);
  END IF;
  RETURN 'ok';
END $$;
SELECT 'dup_witness_mem', mc_check_dup_mem();

-- 2. Subset mode with NULLs in witness -> still serves from stored summary.
SELECT 'subset_with_nulls', mc_check($q$
  SELECT count(*), avg((f.metrics->>'overall')::float8)
  FROM mc_facts f
  WHERE f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-05-01'
    AND f.entity_id IN (SELECT entity_id FROM mc_groups WHERE group_id = 10)
    AND f.entity_id IN (SELECT entity_id FROM mc_witness_nulls)
$q$, true);

-- 3. Subset mode missing a live member -> falls back cleanly to join.
SELECT 'subset_missing_member', mc_check($q$
  SELECT count(*), avg((f.metrics->>'overall')::float8)
  FROM mc_facts f
  WHERE f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-05-01'
    AND f.entity_id IN (SELECT entity_id FROM mc_groups WHERE group_id = 10)
    AND f.entity_id IN (SELECT entity_id FROM mc_witness_short)
$q$, false);

-- 4. Empty live key (nlive = 0) in subset mode -> serves from stored summary with 0 rows counted.
SELECT set_config('mc_test.empty_group', '99', false) IS NOT NULL AS set_empty_group;
SELECT 'subset_empty_live', mc_check($q$
  SELECT count(*), avg((f.metrics->>'overall')::float8)
  FROM mc_facts f
  WHERE f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-05-01'
    AND f.entity_id IN (SELECT entity_id FROM mc_groups WHERE group_id = current_setting('mc_test.empty_group')::int)
    AND f.entity_id IN (SELECT entity_id FROM mc_witness_short)
$q$, true);

-- 5. Exact-equality mode (MATERIALIZED unique-dim CTE): exact match -> stored summary.
SELECT 'exact_cte_match', mc_check($q$
  WITH d AS MATERIALIZED (
    SELECT entity_id FROM mc_items
    WHERE entity_id IN (SELECT entity_id FROM mc_groups WHERE group_id = 10)
  )
  SELECT count(*), avg((f.metrics->>'overall')::float8)
  FROM mc_facts f JOIN d ON d.entity_id = f.entity_id
  WHERE f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-05-01'
$q$, true);

-- 6. Exact-equality mode missing a member -> falls back cleanly to join.
DELETE FROM mc_items WHERE entity_id = 4;
SELECT 'exact_cte_missing', mc_check($q$
  WITH d AS MATERIALIZED (
    SELECT entity_id FROM mc_items
    WHERE entity_id IN (SELECT entity_id FROM mc_groups WHERE group_id = 10)
  )
  SELECT count(*), avg((f.metrics->>'overall')::float8)
  FROM mc_facts f JOIN d ON d.entity_id = f.entity_id
  WHERE f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-05-01'
$q$, false);
INSERT INTO mc_items VALUES (4, 1);

-- 7. Exact-equality mode with nlive = 0 -> empty CTE matches empty live set on stored summary.
SELECT 'exact_cte_empty_live', mc_check($q$
  WITH d AS MATERIALIZED (
    SELECT entity_id FROM mc_items
    WHERE entity_id IN (SELECT entity_id FROM mc_groups WHERE group_id = current_setting('mc_test.empty_group')::int)
  )
  SELECT count(*), avg((f.metrics->>'overall')::float8)
  FROM mc_facts f JOIN d ON d.entity_id = f.entity_id
  WHERE f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-05-01'
$q$, true);

-- 8. member_cover ExprState rescan leak check: 250 LATERAL rescans must not grow ExecutorState.
CREATE FUNCTION mc_probe_rescan(g int) RETURNS bigint LANGUAGE plpgsql VOLATILE AS $$
DECLARE
  b bigint;
BEGIN
  IF g = 10 OR g = 250 THEN
    SELECT coalesce(sum(used_bytes), 0) INTO b
      FROM pg_backend_memory_contexts
      WHERE name = 'ExecutorState';
    IF g = 10 THEN
      PERFORM set_config('mc_test.rescan_first', b::text, true);
    ELSE
      PERFORM set_config('mc_test.rescan_last', b::text, true);
    END IF;
  END IF;
  RETURN g;
END $$;

CREATE FUNCTION mc_check_rescan_leak() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  tot bigint;
  m0 bigint;
  m1 bigint;
  delta bigint;
BEGIN
  PERFORM set_config('mc_test.rescan_first', '0', true);
  PERFORM set_config('mc_test.rescan_last', '0', true);
  SELECT sum(sub.n + mc_probe_rescan(g) * 0) INTO tot
  FROM generate_series(1, 250) g
  CROSS JOIN LATERAL (
    SELECT count(*) AS n
    FROM mc_facts f
    WHERE f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-05-01'
      AND f.entity_id IN (SELECT entity_id FROM mc_groups WHERE group_id = 10)
      AND f.entity_id = ANY(ARRAY[1, 2, 3, 4, g])
  ) sub;
  m0 := current_setting('mc_test.rescan_first')::bigint;
  m1 := current_setting('mc_test.rescan_last')::bigint;
  delta := m1 - m0;
  IF m0 = 0 OR m1 = 0 OR tot IS NULL OR tot = 0 THEN
    RETURN format('PROBE_MISSED tot=%s m0=%s m1=%s', tot, m0, m1);
  END IF;
  IF delta >= 8192 THEN
    RETURN format('RESCAN_EXPR_LEAK delta=%s', delta);
  END IF;
  RETURN 'ok';
END $$;
SELECT 'member_cover_rescan_mem', mc_check_rescan_leak();

DROP FUNCTION mc_check_rescan_leak();
DROP FUNCTION mc_probe_rescan(int);
DROP FUNCTION mc_check_dup_mem();
DROP FUNCTION mc_check(text, boolean);
DROP FUNCTION mc_probe_witness(int, int);
DROP TABLE mc_facts, mc_witness_short, mc_witness_nulls, mc_witness_dup, mc_items, mc_groups;
DROP EXTENSION pg_sift;
