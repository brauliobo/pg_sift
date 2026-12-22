-- Sift Scope Summary runtime fallback on a non-superset dual-scope intersection
-- hands off to the cheaper Sift Aggregate (Scope Route + sift_preagg) path
-- instead of falling back to stock PostgreSQL HashAggregate + Seq Scan.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;

CREATE TABLE mem1 (k1 int NOT NULL, ent_id int NOT NULL);
CREATE TABLE mem2 (k2 int NOT NULL, ent_id int NOT NULL);
CREATE TABLE facts (
  id bigint NOT NULL,
  ent_id int NOT NULL,
  d date NOT NULL,
  c1 int NOT NULL,
  val bigint NOT NULL
);

-- Non-superset intersection (k1=1 vs k2=1): ents 1..44 vs 21..64 -> 21..44.
-- True superset (k1=2 vs k2=2): ents 1..64 vs 21..44 -> 21..44.
INSERT INTO mem1 SELECT 1, e FROM generate_series(1, 44) e;
INSERT INTO mem1 SELECT 2, e FROM generate_series(1, 64) e;
INSERT INTO mem2 SELECT 1, e FROM generate_series(21, 64) e;
INSERT INTO mem2 SELECT 2, e FROM generate_series(21, 44) e;
CREATE UNIQUE INDEX mem1_pk ON mem1 (ent_id, k1);
CREATE UNIQUE INDEX mem2_pk ON mem2 (ent_id, k2);

INSERT INTO facts
SELECT ((e - 1) * 4096 + i)::bigint,
       e,
       date '2025-01-01' + (i % 120),
       (i % 4) + 1,
       ((i % 10) + 1)::bigint
FROM generate_series(1, 64) e, generate_series(1, 4096) i;

VACUUM (FREEZE, ANALYZE) facts, mem1, mem2;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, d, c1, val)
  WITH (key_order = 'ent_id, d');
CREATE INDEX scope_a ON facts USING sift_scope (ent_id, d)
  WITH (base = col_idx, pairs = 'mem1(ent_id, k1)', measures = 'val', refresh = 'manual');
CREATE INDEX scope_b ON facts USING sift_scope (ent_id, d)
  WITH (base = col_idx, pairs = 'mem2(ent_id, k2)', measures = 'val', refresh = 'manual');
CREATE INDEX preagg_a ON facts USING sift_preagg (ent_id, c1) INCLUDE (val)
  WITH (base = col_idx, measures = 'count(*), sum(val)', granularity = 'granule');
ANALYZE facts, mem1, mem2;

-- Case 1: non-superset dual-scope intersection falls back to Sift Aggregate + preagg_a.
DO $$
DECLARE
  q text := $q$
    SELECT c1, count(*) AS cnt, sum(val) AS tot
    FROM facts
    WHERE ent_id IN (SELECT ent_id FROM mem1 WHERE k1 = 1)
      AND ent_id IN (SELECT ent_id FROM mem2 WHERE k2 = 1)
    GROUP BY c1
  $q$;
  diff_cnt bigint;
  plan jsonb;
  exec_hits bigint;
  has_seq_scan boolean;
  derived_idx text;
BEGIN
  EXECUTE 'CREATE TEMP TABLE out_on_1 AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE out_off_1 AS ' || q;
  SET LOCAL sift.enable_agg = on;

  SELECT count(*) INTO diff_cnt
  FROM (
    (SELECT * FROM out_on_1 EXCEPT ALL SELECT * FROM out_off_1)
    UNION ALL
    (SELECT * FROM out_off_1 EXCEPT ALL SELECT * FROM out_on_1)
  ) d;
  IF diff_cnt <> 0 THEN
    RAISE EXCEPTION 'case 1 parity mismatch: % differing rows', diff_cnt;
  END IF;

  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan;
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan;

  exec_hits := COALESCE((plan->0->'Plan'->>'Shared Hit Blocks')::bigint, 0);
  has_seq_scan := EXISTS (
    SELECT 1
    FROM jsonb_path_query(plan, '$.** ? (@."Node Type" == "Seq Scan" && @."Relation Name" == "facts" && @."Actual Loops" > 0)')
  );
  derived_idx := jsonb_path_query_first(plan, '$.** ? (exists(@."Derived Index"))')->>'Derived Index';

  IF has_seq_scan OR exec_hits > 100 OR derived_idx IS DISTINCT FROM 'preagg_a' THEN
    RAISE EXCEPTION 'case 1 failed: has_seq_scan=%, exec_hits=%, derived_idx=%',
      has_seq_scan, exec_hits, COALESCE(derived_idx, '<none>');
  END IF;
END $$;

-- Case 2: projected expression + HAVING over non-superset dual-scope fallback.
DO $$
DECLARE
  q text := $q$
    SELECT c1, (sum(val) / count(*))::bigint AS avg_floor
    FROM facts
    WHERE ent_id IN (SELECT ent_id FROM mem1 WHERE k1 = 1)
      AND ent_id IN (SELECT ent_id FROM mem2 WHERE k2 = 1)
    GROUP BY c1
    HAVING count(*) > 0
  $q$;
  diff_cnt bigint;
  plan jsonb;
  exec_hits bigint;
  has_seq_scan boolean;
  derived_idx text;
BEGIN
  EXECUTE 'CREATE TEMP TABLE out_on_2 AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE out_off_2 AS ' || q;
  SET LOCAL sift.enable_agg = on;

  SELECT count(*) INTO diff_cnt
  FROM (
    (SELECT * FROM out_on_2 EXCEPT ALL SELECT * FROM out_off_2)
    UNION ALL
    (SELECT * FROM out_off_2 EXCEPT ALL SELECT * FROM out_on_2)
  ) d;
  IF diff_cnt <> 0 THEN
    RAISE EXCEPTION 'case 2 parity mismatch: % differing rows', diff_cnt;
  END IF;

  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan;
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan;

  exec_hits := COALESCE((plan->0->'Plan'->>'Shared Hit Blocks')::bigint, 0);
  has_seq_scan := EXISTS (
    SELECT 1
    FROM jsonb_path_query(plan, '$.** ? (@."Node Type" == "Seq Scan" && @."Relation Name" == "facts" && @."Actual Loops" > 0)')
  );
  derived_idx := jsonb_path_query_first(plan, '$.** ? (exists(@."Derived Index"))')->>'Derived Index';

  IF has_seq_scan OR exec_hits > 100 OR derived_idx IS DISTINCT FROM 'preagg_a' THEN
    RAISE EXCEPTION 'case 2 failed: has_seq_scan=%, exec_hits=%, derived_idx=%',
      has_seq_scan, exec_hits, COALESCE(derived_idx, '<none>');
  END IF;
END $$;

-- Case 3: true superset dual-scope intersection still answers from Stored summary.
DO $$
DECLARE
  q text := $q$
    SELECT count(*) AS cnt, sum(val) AS tot
    FROM facts
    WHERE ent_id IN (SELECT ent_id FROM mem1 WHERE k1 = 2)
      AND ent_id IN (SELECT ent_id FROM mem2 WHERE k2 = 2)
  $q$;
  plan jsonb;
  src text;
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan;
  src := plan->0->'Plan'->>'Scope Source';
  IF src IS DISTINCT FROM 'Stored summary' THEN
    RAISE EXCEPTION 'case 3 failed: expected Stored summary, got %', COALESCE(src, '<none>');
  END IF;
END $$;

DROP TABLE facts, mem1, mem2 CASCADE;
DROP EXTENSION pg_sift;
