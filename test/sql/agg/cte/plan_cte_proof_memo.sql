\set ON_ERROR_STOP on
SET client_min_messages = warning;
LOAD 'pg_sift';
SET jit = off;
SET sift.enable_scan = on;
SET sift.enable_col_scan = on;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

CREATE TEMP TABLE cte_memo_groups (
  grp_id int PRIMARY KEY,
  bucket int NOT NULL
);
INSERT INTO cte_memo_groups SELECT i, i % 4 FROM generate_series(1, 32) i;

CREATE TEMP TABLE cte_memo_items (
  item_id int PRIMARY KEY,
  grp_id int NOT NULL,
  recorded_on date NOT NULL,
  metric float8 NOT NULL,
  divisor int NOT NULL
);
INSERT INTO cte_memo_items
SELECT i, 1 + (i % 32), date '2025-03-01' + (i % 60), (1 + (i % 10))::float8, 1 + (i % 5)
FROM generate_series(1, 8192) i;

VACUUM (FREEZE, ANALYZE) cte_memo_groups, cte_memo_items;

CREATE INDEX cte_memo_items_col ON cte_memo_items USING sift_col (item_id, grp_id, recorded_on, metric, divisor)
  WITH (preagg = 'off');

CREATE FUNCTION pg_temp.pipeline_sql() RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
SELECT $q$
WITH g AS MATERIALIZED (
  SELECT grp_id FROM cte_memo_groups WHERE bucket IN (0, 1)
),
u AS (
  SELECT m.item_id, m.grp_id, m.recorded_on, m.metric, 'a'::text AS tag
  FROM cte_memo_items m JOIN g ON g.grp_id = m.grp_id
  WHERE m.recorded_on BETWEEN date '2025-03-01' AND date '2025-03-31'
  UNION ALL
  SELECT m.item_id, m.grp_id, m.recorded_on, m.metric, 'b'::text AS tag
  FROM cte_memo_items m JOIN g ON g.grp_id = m.grp_id
  WHERE m.recorded_on BETWEEN date '2025-04-01' AND date '2025-04-30'
),
agg AS (
  SELECT grp_id, tag, round(avg(metric)::numeric, 6) AS avg_m, count(*) AS cnt
  FROM u GROUP BY 1, 2
),
win AS (
  SELECT grp_id, tag, avg_m, cnt,
         lag(avg_m) OVER (PARTITION BY grp_id ORDER BY tag) AS prev_m
  FROM agg
),
filt AS (
  SELECT * FROM win WHERE tag = 'b'
),
diff AS (
  SELECT grp_id, avg_m, prev_m, cnt, avg_m - coalesce(prev_m, 0) AS delta
  FROM filt
),
tot AS (
  SELECT grp_id, avg_m, delta, cnt, sum(cnt) OVER () AS total_cnt
  FROM diff
)
SELECT grp_id, avg_m, delta, cnt, total_cnt FROM tot ORDER BY grp_id
$q$;
$fn$;

-- 1. Answer parity against stock PostgreSQL
DO $$
DECLARE
  q text := pg_temp.pipeline_sql();
  v_ab int;
  v_ba int;
BEGIN
  EXECUTE 'CREATE TEMP TABLE res_sift AS ' || q;
  PERFORM set_config('sift.enable_agg', 'off', true);
  PERFORM set_config('sift.enable_scan', 'off', true);
  PERFORM set_config('sift.enable_col_scan', 'off', true);
  EXECUTE 'CREATE TEMP TABLE res_pg AS ' || q;
  SELECT count(*) INTO v_ab FROM (TABLE res_sift EXCEPT ALL TABLE res_pg) d;
  SELECT count(*) INTO v_ba FROM (TABLE res_pg EXCEPT ALL TABLE res_sift) d;
  IF v_ab <> 0 OR v_ba <> 0 OR (SELECT count(*) FROM res_sift) = 0 THEN
    RAISE EXCEPTION 'pipeline parity mismatch: ab=%, ba=%', v_ab, v_ba;
  END IF;
  DROP TABLE res_sift, res_pg;
END$$;

-- 2. Planner memory stays within 1.50x PG baseline on multi-CTE chain
BEGIN READ ONLY;
DO $$
DECLARE
  q text := pg_temp.pipeline_sql();
  j_on jsonb;
  j_off jsonb;
  prov text;
  on_kb int;
  off_kb int;
BEGIN
  EXECUTE 'EXPLAIN (MEMORY, SUMMARY ON, FORMAT JSON) ' || q INTO j_on;
  EXECUTE 'EXPLAIN (MEMORY, SUMMARY ON, FORMAT JSON) ' || q INTO j_on;
  SELECT elem->>'Custom Plan Provider' INTO prov
  FROM jsonb_path_query(j_on->0->'Plan', 'strict $.** ? (exists(@."Custom Plan Provider"))') elem LIMIT 1;

  PERFORM set_config('sift.enable_agg', 'off', true);
  PERFORM set_config('sift.enable_scan', 'off', true);
  PERFORM set_config('sift.enable_col_scan', 'off', true);
  EXECUTE 'EXPLAIN (MEMORY, SUMMARY ON, FORMAT JSON) ' || q INTO j_off;
  EXECUTE 'EXPLAIN (MEMORY, SUMMARY ON, FORMAT JSON) ' || q INTO j_off;

  on_kb := (j_on->0->'Planning'->>'Memory Used')::int;
  off_kb := (j_off->0->'Planning'->>'Memory Used')::int;

  IF coalesce(prov, '') <> 'Sift Aggregate' OR on_kb <= 0 OR off_kb <= 0 THEN
    RAISE EXCEPTION 'expected Sift Aggregate and positive memory: prov=%, on=%, off=%', prov, on_kb, off_kb;
  END IF;
  IF on_kb * 100 > off_kb * 150 THEN
    RAISE EXCEPTION 'multi-CTE planner memory exceeds 1.50x baseline: sift=%kB vs pg=%kB (%x)',
      on_kb, off_kb, round(on_kb::numeric / GREATEST(off_kb, 1), 2);
  END IF;
END$$;
COMMIT;

-- 3. Raising CTE expressions preserve exact error semantics
UPDATE cte_memo_items SET divisor = 0 WHERE item_id = 1;
DO $$
DECLARE
  q text := $q$
    WITH base AS MATERIALIZED (
      SELECT grp_id, 100 / divisor AS ratio FROM cte_memo_items
    ),
    a AS (SELECT grp_id, sum(ratio) AS s FROM base GROUP BY grp_id),
    b AS (SELECT grp_id, max(ratio) AS m FROM base GROUP BY grp_id)
    SELECT count(*) FROM a JOIN b USING (grp_id)
  $q$;
  sift_state text := 'ok';
  pg_state text := 'ok';
  c bigint;
BEGIN
  BEGIN
    EXECUTE q INTO c;
  EXCEPTION WHEN division_by_zero THEN
    sift_state := SQLSTATE;
  END;
  PERFORM set_config('sift.enable_agg', 'off', true);
  PERFORM set_config('sift.enable_scan', 'off', true);
  PERFORM set_config('sift.enable_col_scan', 'off', true);
  BEGIN
    EXECUTE q INTO c;
  EXCEPTION WHEN division_by_zero THEN
    pg_state := SQLSTATE;
  END;
  IF sift_state <> '22012' OR pg_state <> '22012' THEN
    RAISE EXCEPTION 'raising parity mismatch: sift=%, pg=%', sift_state, pg_state;
  END IF;
END$$;
UPDATE cte_memo_items SET divisor = 1 WHERE item_id = 1;

-- 4. Plan invalidation and replan safety (no stale memo across replans)
PREPARE cte_memo_prep AS
WITH g AS MATERIALIZED (
  SELECT grp_id FROM cte_memo_groups WHERE bucket IN (0, 1)
),
u AS (
  SELECT m.item_id, m.grp_id, m.metric, 'a'::text AS tag
  FROM cte_memo_items m JOIN g ON g.grp_id = m.grp_id
  WHERE m.recorded_on BETWEEN date '2025-03-01' AND date '2025-03-31'
  UNION ALL
  SELECT m.item_id, m.grp_id, m.metric, 'b'::text AS tag
  FROM cte_memo_items m JOIN g ON g.grp_id = m.grp_id
  WHERE m.recorded_on BETWEEN date '2025-04-01' AND date '2025-04-30'
),
agg AS (
  SELECT grp_id, tag, round(avg(metric)::numeric, 6) AS avg_m, count(*) AS cnt
  FROM u GROUP BY 1, 2
)
SELECT grp_id, tag, avg_m, cnt FROM agg ORDER BY grp_id, tag;

DO $$
DECLARE
  j_before jsonb;
  j_after_drop jsonb;
  j_after_recreate jsonb;
  cnt_before int;
  cnt_after int;
BEGIN
  EXECUTE 'EXPLAIN (FORMAT JSON) EXECUTE cte_memo_prep' INTO j_before;
  IF j_before::text NOT LIKE '%Sift Aggregate%' THEN
    RAISE EXCEPTION 'expected Sift Aggregate before invalidation';
  END IF;
  SELECT count(*) INTO cnt_before FROM (SELECT 1) s;

  -- Invalidate cached plan by dropping the columnar index
  DROP INDEX cte_memo_items_col;
  EXECUTE 'EXPLAIN (FORMAT JSON) EXECUTE cte_memo_prep' INTO j_after_drop;
  IF j_after_drop::text LIKE '%Sift Aggregate%' THEN
    RAISE EXCEPTION 'unexpected Sift Aggregate after dropping index';
  END IF;

  -- Recreate index and alter table to trigger another invalidation/replan
  CREATE INDEX cte_memo_items_col ON cte_memo_items USING sift_col (item_id, grp_id, recorded_on, metric, divisor)
    WITH (preagg = 'off');
  ALTER TABLE cte_memo_items ADD COLUMN extra int DEFAULT 0;
  EXECUTE 'EXPLAIN (FORMAT JSON) EXECUTE cte_memo_prep' INTO j_after_recreate;
  IF j_after_recreate::text NOT LIKE '%Sift Aggregate%' THEN
    RAISE EXCEPTION 'expected Sift Aggregate after recreating index';
  END IF;

  CREATE TEMP TABLE prep_sift AS EXECUTE cte_memo_prep;
  PERFORM set_config('sift.enable_agg', 'off', true);
  PERFORM set_config('sift.enable_scan', 'off', true);
  PERFORM set_config('sift.enable_col_scan', 'off', true);
  CREATE TEMP TABLE prep_pg AS EXECUTE cte_memo_prep;
  SELECT count(*) INTO cnt_before FROM (TABLE prep_sift EXCEPT ALL TABLE prep_pg) d;
  SELECT count(*) INTO cnt_after FROM (TABLE prep_pg EXCEPT ALL TABLE prep_sift) d;
  IF cnt_before <> 0 OR cnt_after <> 0 OR (SELECT count(*) FROM prep_sift) = 0 THEN
    RAISE EXCEPTION 'replan parity mismatch: ab=%, ba=%', cnt_before, cnt_after;
  END IF;
  DROP TABLE prep_sift, prep_pg;
END$$;

SELECT 'ok' AS plan_cte_proof_memo_status;

DEALLOCATE cte_memo_prep;
DROP FUNCTION pg_temp.pipeline_sql();
DROP TABLE cte_memo_items, cte_memo_groups;
RESET maintenance_work_mem;
RESET work_mem;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET sift.enable_col_scan;
RESET sift.enable_scan;
RESET jit;
RESET client_min_messages;
