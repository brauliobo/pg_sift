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
  slack_bytes bigint
);

INSERT INTO metrics
SELECT '0_initial', sp.parts, st.size_bytes, st.slack_bytes
FROM sift.status('preagg_gran') st, sift.space('preagg_gran') sp;

-- 50 rounds of 1-row updates across different granules with zero row growth.
DO $$
DECLARE r int;
BEGIN
  FOR r IN 1..50 LOOP
    UPDATE facts SET val = val + 1 WHERE id = ((r - 1) * 4000) % 200000 + 100;
    PERFORM sift.maintain('facts_col');
    PERFORM sift.maintain('preagg_gran');
  END LOOP;
END $$;

INSERT INTO metrics
SELECT '1_after_50_rounds', sp.parts, st.size_bytes, st.slack_bytes
FROM sift.status('preagg_gran') st, sift.space('preagg_gran') sp;

DO $$
DECLARE
  b record;
  a record;
BEGIN
  SELECT * INTO b FROM metrics WHERE stage = '0_initial';
  SELECT * INTO a FROM metrics WHERE stage = '1_after_50_rounds';
  IF a.parts > 2 OR a.size_bytes > b.size_bytes * 2 THEN
    RAISE EXCEPTION 'preagg_gran stayed fragmented (parts: % -> %, size_bytes: % -> %, slack_bytes: % -> %)',
      b.parts, a.parts, b.size_bytes, a.size_bytes, b.slack_bytes, a.slack_bytes;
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
