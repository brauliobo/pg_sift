-- Pure Sift Scope Summary planning short-circuits sift_agg_price_preagg() when
-- a winning Sift Scope Summary path already sits on output_rel, avoiding
-- linear planning buffer-hit growth across sibling sift_preagg indexes.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;

CREATE TABLE mem1 (k1 int NOT NULL, ent_id int NOT NULL);
CREATE TABLE facts (
  id bigint NOT NULL,
  ent_id int NOT NULL,
  d date NOT NULL,
  c1 int NOT NULL,
  c2 int NOT NULL,
  c3 int NOT NULL,
  val bigint NOT NULL
);

INSERT INTO mem1 SELECT 1, e FROM generate_series(1, 16) e;
INSERT INTO mem1 SELECT 2, e FROM generate_series(17, 32) e;
CREATE UNIQUE INDEX mem1_pk ON mem1 (ent_id, k1);

INSERT INTO facts
SELECT ((e - 1) * 1024 + i)::bigint,
       e,
       date '2025-01-01' + (i % 120),
       (i % 4) + 1,
       (i % 200) + 1,
       (i % 10) + 1,
       ((i % 10) + 1)::bigint
FROM generate_series(1, 64) e, generate_series(1, 1024) i;

VACUUM (FREEZE, ANALYZE) facts, mem1;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, d, c1, c2, c3, val)
  WITH (key_order = 'ent_id, d');
CREATE INDEX scope_a ON facts USING sift_scope (ent_id, d)
  WITH (base = col_idx, pairs = 'mem1(ent_id, k1)', measures = 'val', refresh = 'manual');
ANALYZE facts, mem1;

CREATE TEMP TABLE plan_hit_stats (
  plan_hits_0 bigint
);

DO $$
DECLARE
  q text := $q$
    SELECT count(*) AS cnt, sum(val) AS tot
    FROM facts
    WHERE ent_id IN (SELECT ent_id FROM mem1 WHERE k1 = 1)
  $q$;
  plan jsonb;
  hits0 bigint;
  prov text;
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan;
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan;
  prov := plan->0->'Plan'->>'Custom Plan Provider';
  IF prov IS DISTINCT FROM 'Sift Scope Summary' THEN
    RAISE EXCEPTION 'expected Sift Scope Summary with 0 preaggs, got %', COALESCE(prov, '<none>');
  END IF;
  hits0 := COALESCE((plan->0->'Planning'->>'Shared Hit Blocks')::bigint, 0);
  INSERT INTO plan_hit_stats (plan_hits_0) VALUES (hits0);
END $$;

CREATE INDEX pa1 ON facts USING sift_preagg (ent_id, c1) INCLUDE (val) WITH (base = col_idx, measures = 'count(*), sum(val)', granularity = 'granule');
CREATE INDEX pa2 ON facts USING sift_preagg (ent_id, c2) INCLUDE (val) WITH (base = col_idx, measures = 'count(*), sum(val)', granularity = 'granule');
CREATE INDEX pa3 ON facts USING sift_preagg (ent_id, c3) INCLUDE (val) WITH (base = col_idx, measures = 'count(*), sum(val)', granularity = 'granule');
CREATE INDEX pa4 ON facts USING sift_preagg (ent_id, c1, c3) INCLUDE (val) WITH (base = col_idx, measures = 'count(*), sum(val)', granularity = 'granule');
CREATE INDEX pa5 ON facts USING sift_preagg (ent_id, d) INCLUDE (val) WITH (base = col_idx, measures = 'count(*), sum(val)', granularity = 'granule');
CREATE INDEX pa6 ON facts USING sift_preagg (ent_id, d, c1) INCLUDE (val) WITH (base = col_idx, measures = 'count(*), sum(val)', granularity = 'granule');
CREATE INDEX pa7 ON facts USING sift_preagg (ent_id, d, c3) INCLUDE (val) WITH (base = col_idx, measures = 'count(*), sum(val)', granularity = 'granule');
CREATE INDEX pa8 ON facts USING sift_preagg (ent_id, c1, c2) INCLUDE (val) WITH (base = col_idx, measures = 'count(*), sum(val)', granularity = 'granule');
ANALYZE facts;

DO $$
DECLARE
  q text := $q$
    SELECT count(*) AS cnt, sum(val) AS tot
    FROM facts
    WHERE ent_id IN (SELECT ent_id FROM mem1 WHERE k1 = 1)
  $q$;
  diff_cnt bigint;
  plan jsonb;
  hits0 bigint;
  hits8 bigint;
  prov text;
BEGIN
  EXECUTE 'CREATE TEMP TABLE out_on AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE out_off AS ' || q;
  SET LOCAL sift.enable_agg = on;

  SELECT count(*) INTO diff_cnt
  FROM (
    (SELECT * FROM out_on EXCEPT ALL SELECT * FROM out_off)
    UNION ALL
    (SELECT * FROM out_off EXCEPT ALL SELECT * FROM out_on)
  ) d;
  IF diff_cnt <> 0 THEN
    RAISE EXCEPTION 'parity mismatch: % differing rows', diff_cnt;
  END IF;

  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan;
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan;
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan;

  prov := plan->0->'Plan'->>'Custom Plan Provider';
  IF prov IS DISTINCT FROM 'Sift Scope Summary' THEN
    RAISE EXCEPTION 'expected Sift Scope Summary with 8 preaggs, got %', COALESCE(prov, '<none>');
  END IF;
  hits8 := COALESCE((plan->0->'Planning'->>'Shared Hit Blocks')::bigint, 0);
  SELECT s.plan_hits_0 INTO hits0 FROM plan_hit_stats s LIMIT 1;

  IF (hits8 - hits0) > 2 THEN
    RAISE EXCEPTION 'planning buffer hits grew by +% (0 preaggs=%, 8 preaggs=%)',
      (hits8 - hits0), hits0, hits8;
  END IF;
END $$;

DROP TABLE facts, mem1 CASCADE;
DROP EXTENSION pg_sift;
