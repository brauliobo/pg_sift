\set ON_ERROR_STOP on
\pset pager off

CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE facts (
  id int PRIMARY KEY,
  k2 int NOT NULL,
  tag date NOT NULL,
  k1 int NOT NULL,
  val int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT i, (i % 200) + 1, DATE '2025-01-01' + (i % 60), (i % 5) + 1, (i % 100) + 1
FROM generate_series(1, 200000) i; -- 200k rows span multiple granule parts to exercise dirty repack

VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX facts_col ON facts USING sift_col (id, k2, tag, k1, val)
  WITH (key_order='id', preagg='off', track_changes='ctid');

CREATE INDEX preagg_gran ON facts USING sift_preagg (k2, date_trunc('month', tag::timestamp), k1)
  INCLUDE (val)
  WITH (base='facts_col', granularity='granule', measures='count(*), sum(val)', refresh='manual');

CREATE TEMP TABLE metrics (
  stage text,
  parts bigint,
  size_bytes bigint,
  slack_bytes bigint,
  shared_hit bigint
);

CREATE FUNCTION pg_temp.measure_hit() RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
  plan json;
BEGIN
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT k1, count(*), sum(val) FROM facts GROUP BY k1' INTO plan;
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT k1, count(*), sum(val) FROM facts GROUP BY k1' INTO plan;
  RETURN (plan->0->'Plan'->>'Shared Hit Blocks')::bigint;
END $$;

INSERT INTO metrics
SELECT '0_initial', sp.parts, st.size_bytes, st.slack_bytes, pg_temp.measure_hit()
FROM sift.status('preagg_gran') st, sift.space('preagg_gran') sp;

-- 50 rounds of 1-row updates across different granules with zero row growth.
CREATE TEMP TABLE round_metrics (
  round int,
  parts bigint,
  size_bytes bigint,
  slack_bytes bigint,
  shared_hit bigint
);
DO $$
DECLARE r int;
BEGIN
  FOR r IN 1..50 LOOP
    UPDATE facts SET val = val + 1 WHERE id = ((r - 1) * 4000) % 200000 + 100;
    PERFORM sift.maintain('facts_col');
    PERFORM sift.maintain('preagg_gran');
    INSERT INTO round_metrics
    SELECT r, sp.parts, st.size_bytes, st.slack_bytes, pg_temp.measure_hit()
    FROM sift.status('preagg_gran') st, sift.space('preagg_gran') sp;
  END LOOP;
END $$;

INSERT INTO metrics
SELECT '1_after_50_rounds', sp.parts, st.size_bytes, st.slack_bytes, pg_temp.measure_hit()
FROM sift.status('preagg_gran') st, sift.space('preagg_gran') sp;

DO $$
DECLARE
  b record;
  max_parts bigint;
  max_size bigint;
  max_hit bigint;
  repacks bigint;
  /* SIFT_PREAGG_DEAD_PCT (15%) triggers repack before more than ceil(100/15)+1 parts accumulate. */
  part_bound constant bigint := ceil(100.0 / 15) + 1;
BEGIN
  SELECT * INTO b FROM metrics WHERE stage = '0_initial';
  SELECT max(parts), max(size_bytes), max(shared_hit) INTO max_parts, max_size, max_hit FROM round_metrics;
  SELECT count(*) INTO repacks
  FROM (SELECT parts, lag(parts) OVER (ORDER BY round) AS prev_parts FROM round_metrics) t
  WHERE prev_parts IS NOT NULL AND parts < prev_parts;
  IF max_parts > part_bound OR max_size >= b.size_bytes * 3 OR max_hit > b.shared_hit * 2 OR repacks < 1 THEN
    RAISE EXCEPTION 'preagg_gran repack check failed (init_parts: %, max_parts: % > %, init_size: %, max_size: %, init_hit: %, max_hit: %, repacks: %)',
      b.parts, max_parts, part_bound, b.size_bytes, max_size, b.shared_hit, max_hit, repacks;
  END IF;
END $$;

SELECT 'bounded' AS repack_status;

-- Bidirectional EXCEPT ALL parity between sift ON and OFF.
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT k1, count(*)::bigint AS cnt, sum(val)::bigint AS sum_v
FROM facts GROUP BY k1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT k1, count(*)::bigint AS cnt, sum(val)::bigint AS sum_v
FROM facts GROUP BY k1;

SELECT count(*) AS diff_cnt FROM (
  (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
  UNION ALL
  (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
) d;
COMMIT;

DROP TABLE facts;
DROP EXTENSION pg_sift;
