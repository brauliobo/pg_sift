-- Idle sift.maintain() on a sift_preagg index with >128 ledger pages (>2,560
-- linked granules) shrinks via copy-on-write of touched ledger pages instead
-- of bailing out on SIFT_TAIL_LIST_PAGES.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.progress_notices = off;
SET client_min_messages = warning;

-- Control: 200 daily parts (~10 surviving ledger pages).
CREATE TABLE facts_small (
  id bigserial NOT NULL,
  entity_id bigint NOT NULL,
  ts date NOT NULL,
  deleted_at timestamptz,
  doc jsonb NOT NULL
);

INSERT INTO facts_small (entity_id, ts, doc)
SELECT d,
       DATE '2022-01-01' + (d - 1),
       jsonb_build_object('m', jsonb_build_object('k1', (d % 10)::float8))
FROM generate_series(1, 400) d;

VACUUM (FREEZE) facts_small;

CREATE INDEX facts_small_col ON facts_small USING sift_col (id, entity_id, ts, deleted_at, doc)
  WITH (key_order='entity_id, ts', time_slice='1 day', paths='doc.m.* float8');

CREATE INDEX preagg_small ON facts_small USING sift_preagg (entity_id, ts)
  WITH (base=facts_small_col, unnest='doc.m.*', measures='avg(value), count(distinct id)', granularity=granule)
  WHERE deleted_at IS NULL;

-- Target: 2,650 daily parts (>128 ledger pages) plus large initial days whose
-- deletion frees reusable space below a sparse tail.
CREATE TABLE facts (
  id bigserial NOT NULL,
  entity_id bigint NOT NULL,
  ts date NOT NULL,
  deleted_at timestamptz,
  doc jsonb NOT NULL
);

INSERT INTO facts (entity_id, ts, doc)
SELECT e,
       DATE '2014-01-01' + (d - 1),
       jsonb_build_object(
         'm', jsonb_build_object(
           'k1', (e * 1.137 + d * 0.31)::float8, 'k2', (e * 1.271 + d * 0.43)::float8,
           'k3', (e * 1.397 + d * 0.57)::float8, 'k4', (e * 1.513 + d * 0.69)::float8,
           'k5', (e * 1.637 + d * 0.81)::float8, 'k6', (e * 1.771 + d * 0.93)::float8,
           'k7', (e * 1.897 + d * 1.07)::float8, 'k8', (e * 2.013 + d * 1.19)::float8,
           'k9', (e * 2.137 + d * 1.31)::float8, 'k10', (e * 2.271 + d * 1.43)::float8,
           'k11', (e * 2.397 + d * 1.57)::float8, 'k12', (e * 2.513 + d * 1.69)::float8
         )
       )
FROM generate_series(1, 70) d, generate_series(1, 400) e;

INSERT INTO facts (entity_id, ts, doc)
SELECT d,
       DATE '2014-01-01' + 69 + d,
       jsonb_build_object('m', jsonb_build_object('k1', (d % 10)::float8))
FROM generate_series(1, 2700) d;

VACUUM (FREEZE) facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
  WITH (key_order='entity_id, ts', time_slice='1 day', paths='doc.m.* float8');

CREATE INDEX preagg_day ON facts USING sift_preagg (entity_id, ts)
  WITH (base=facts_col, unnest='doc.m.*', measures='avg(value), count(distinct id)', granularity=granule)
  WHERE deleted_at IS NULL;

CREATE TEMP TABLE pre_idle AS
SELECT relation::text AS rel, size_bytes, data_bytes, meta_bytes, free_bytes, reusable_bytes, shrink_blocked_by
FROM sift.status()
WHERE am = 'sift_preagg';

-- Control churn: delete 110 early days + alternating tail days.
DELETE FROM facts_small
WHERE ts < DATE '2022-01-01' + 110
   OR (ts >= DATE '2022-01-01' + 180 AND (entity_id % 2) = 0);
INSERT INTO facts_small (entity_id, ts, doc)
VALUES (9999, DATE '2025-01-01', jsonb_build_object('m', jsonb_build_object('k1', 7.0)));
VACUUM facts_small;
SELECT status FROM sift.maintain('facts_small_col');
SELECT status FROM sift.maintain('preagg_small');

-- Target churn: delete large Days 1..70 + alternating days near the tail.
DELETE FROM facts
WHERE ts < DATE '2014-01-01' + 70
   OR (ts >= DATE '2014-01-01' + 2570 AND (entity_id % 2) = 0);
INSERT INTO facts (entity_id, ts, doc)
VALUES (9999, DATE '2025-01-01', jsonb_build_object('m', jsonb_build_object('k1', 7.0)));
VACUUM facts;
SELECT status FROM sift.maintain('facts_col');
SELECT status FROM sift.maintain('preagg_day');

SELECT txid_current() > 0 AS xid1;
SELECT txid_current() > 0 AS xid2;

-- Append one tail day so prior freed blocks mature into reusable space.
INSERT INTO facts_small (entity_id, ts, doc)
VALUES (9998, DATE '2025-01-02', jsonb_build_object('m', jsonb_build_object('k1', 6.0)));
SELECT status FROM sift.maintain('facts_small_col');
SELECT status FROM sift.maintain('preagg_small');

INSERT INTO facts (entity_id, ts, doc)
VALUES (9998, DATE '2025-01-02', jsonb_build_object('m', jsonb_build_object('k1', 6.0)));
SELECT status FROM sift.maintain('facts_col');
SELECT status FROM sift.maintain('preagg_day');

SELECT txid_current() > 0 AS xid3;
SELECT txid_current() > 0 AS xid4;

-- Run 6 idle maintain passes on both.
SELECT 'small_1' AS step, status FROM sift.maintain('preagg_small');
SELECT 'small_2' AS step, status FROM sift.maintain('preagg_small');
SELECT 'small_3' AS step, status FROM sift.maintain('preagg_small');
SELECT 'small_4' AS step, status FROM sift.maintain('preagg_small');
SELECT 'small_5' AS step, status FROM sift.maintain('preagg_small');
SELECT 'small_6' AS step, status FROM sift.maintain('preagg_small');

SELECT 'large_1' AS step, status FROM sift.maintain('preagg_day');
SELECT 'large_2' AS step, status FROM sift.maintain('preagg_day');
SELECT 'large_3' AS step, status FROM sift.maintain('preagg_day');
SELECT 'large_4' AS step, status FROM sift.maintain('preagg_day');
SELECT 'large_5' AS step, status FROM sift.maintain('preagg_day');
SELECT 'large_6' AS step, status FROM sift.maintain('preagg_day');

CREATE TEMP TABLE post_idle AS
SELECT relation::text AS rel, size_bytes, data_bytes, meta_bytes, free_bytes, reusable_bytes, shrink_blocked_by
FROM sift.status()
WHERE am = 'sift_preagg';

-- Bidirectional EXCEPT ALL parity check on target preagg_day.
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT e.key, count(DISTINCT f.id) AS n_facts, round(avg((e.value)::float8)::numeric, 6) AS avg_val
FROM facts f, LATERAL jsonb_each_text(f.doc->'m') e(key, value)
WHERE f.deleted_at IS NULL
GROUP BY e.key;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT e.key, count(DISTINCT f.id) AS n_facts, round(avg((e.value)::float8)::numeric, 6) AS avg_val
FROM facts f, LATERAL jsonb_each_text(f.doc->'m') e(key, value)
WHERE f.deleted_at IS NULL
GROUP BY e.key;

DO $$
DECLARE
  d1 bigint;
  d2 bigint;
BEGIN
  SELECT count(*) INTO d1 FROM (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off) t;
  SELECT count(*) INTO d2 FROM (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on) t;
  IF d1 <> 0 OR d2 <> 0 THEN
    RAISE EXCEPTION 'PARITY FAILED: on-off=% off-on=%', d1, d2;
  END IF;
END $$;
COMMIT;

DO $$
DECLARE
  sm_pre record;
  sm_post record;
  lg_pre record;
  lg_post record;
BEGIN
  SELECT * INTO sm_pre FROM pre_idle WHERE rel = 'preagg_small';
  SELECT * INTO sm_post FROM post_idle WHERE rel = 'preagg_small';
  SELECT * INTO lg_pre FROM pre_idle WHERE rel = 'preagg_day';
  SELECT * INTO lg_post FROM post_idle WHERE rel = 'preagg_day';

  IF sm_post.size_bytes >= sm_pre.size_bytes THEN
    RAISE EXCEPTION 'CONTROL FAILED: preagg_small did not shrink (pre_size=% post_size=% post_free=%)',
      sm_pre.size_bytes, sm_post.size_bytes, sm_post.free_bytes;
  END IF;

  IF lg_post.size_bytes >= lg_pre.size_bytes THEN
    RAISE EXCEPTION 'LARGE LEDGER DID NOT SHRINK: size % -> %, meta=%, free % -> % (% pct), reusable % -> %',
      lg_pre.size_bytes, lg_post.size_bytes, lg_pre.meta_bytes, lg_pre.free_bytes, lg_post.free_bytes,
      round(100.0 * lg_post.free_bytes / lg_post.size_bytes, 1),
      lg_pre.reusable_bytes, lg_post.reusable_bytes;
  END IF;
END $$;

DROP TABLE facts_small, facts;
DROP EXTENSION pg_sift;
