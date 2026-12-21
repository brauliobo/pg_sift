-- Idle sift.maintain() on a sift_preagg index whose reusable free space sits
-- below a dense live tail of SIFT_PT_PARTHDR pages shrinks the file instead of
-- stalling on want_data + nparts + dir_meta <= hw - cut, and continues past
-- stale tail metadata pages whose gen matches a moved part (post_free_pct < 10%).

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.progress_notices = off;

-- Control: 400 daily parts where deleting every other day leaves 50% holes inside [cut, hw).
CREATE TABLE facts_sparse (
  id bigserial NOT NULL,
  entity_id bigint NOT NULL,
  ts date NOT NULL,
  deleted_at timestamptz,
  doc jsonb NOT NULL
);

INSERT INTO facts_sparse (entity_id, ts, doc)
SELECT d,
       DATE '2022-01-01' + (d - 1),
       jsonb_build_object('m', jsonb_build_object('k1', (r % 10)::float8, 'k2', ((r + 3) % 10)::float8))
FROM generate_series(1, 400) d, generate_series(1, 4) r;

VACUUM (FREEZE) facts_sparse;

CREATE INDEX facts_sparse_col ON facts_sparse USING sift_col (id, entity_id, ts, deleted_at, doc)
  WITH (key_order='entity_id, ts', time_slice='1 day', paths='doc.m.* float8');

CREATE INDEX preagg_sparse ON facts_sparse USING sift_preagg (entity_id, ts)
  WITH (base=facts_sparse_col, unnest='doc.m.*', measures='avg(value), count(distinct id)', granularity=granule)
  WHERE deleted_at IS NULL;

-- Target: identical 400 daily parts, but deleting the oldest 220 days leaves
-- reusable free space below a dense live tail.
CREATE TABLE facts (
  id bigserial NOT NULL,
  entity_id bigint NOT NULL,
  ts date NOT NULL,
  deleted_at timestamptz,
  doc jsonb NOT NULL
);

INSERT INTO facts (entity_id, ts, doc)
SELECT d,
       DATE '2022-01-01' + (d - 1),
       jsonb_build_object('m', jsonb_build_object('k1', (r % 10)::float8, 'k2', ((r + 3) % 10)::float8))
FROM generate_series(1, 400) d, generate_series(1, 4) r;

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

-- Control churn: delete 110 early days + every other day in the second half.
DELETE FROM facts_sparse
WHERE ts < DATE '2022-01-01' + 110
   OR (ts >= DATE '2022-01-01' + 180 AND (entity_id % 2) = 0);
INSERT INTO facts_sparse (entity_id, ts, doc)
SELECT 9999, DATE '2025-01-01', jsonb_build_object('m', jsonb_build_object('k1', 7.0, 'k2', 8.0))
FROM generate_series(1, 4);
VACUUM facts_sparse;
SELECT status FROM sift.maintain('facts_sparse_col');
SELECT status FROM sift.maintain('preagg_sparse');

-- Target churn: delete oldest 220 days (all free space sits below a dense live tail).
DELETE FROM facts WHERE ts < DATE '2022-01-01' + 220;
INSERT INTO facts (entity_id, ts, doc)
SELECT 9999, DATE '2025-01-01', jsonb_build_object('m', jsonb_build_object('k1', 7.0, 'k2', 8.0))
FROM generate_series(1, 4);
VACUUM facts;
SELECT status FROM sift.maintain('facts_col');
SELECT status FROM sift.maintain('preagg_day');

SELECT txid_current() > 0 AS xid1;
SELECT txid_current() > 0 AS xid2;

-- Append one small tail day so prior freed blocks mature into reusable space.
INSERT INTO facts_sparse (entity_id, ts, doc)
SELECT 9998, DATE '2025-01-02', jsonb_build_object('m', jsonb_build_object('k1', 6.0, 'k2', 9.0))
FROM generate_series(1, 4);
SELECT status FROM sift.maintain('facts_sparse_col');
SELECT status FROM sift.maintain('preagg_sparse');

INSERT INTO facts (entity_id, ts, doc)
SELECT 9998, DATE '2025-01-02', jsonb_build_object('m', jsonb_build_object('k1', 6.0, 'k2', 9.0))
FROM generate_series(1, 4);
SELECT status FROM sift.maintain('facts_col');
SELECT status FROM sift.maintain('preagg_day');

SELECT txid_current() > 0 AS xid3;
SELECT txid_current() > 0 AS xid4;

-- Run 6 idle maintain passes on both.
SELECT 'sparse_1' AS step, status FROM sift.maintain('preagg_sparse');
SELECT 'sparse_2' AS step, status FROM sift.maintain('preagg_sparse');
SELECT 'sparse_3' AS step, status FROM sift.maintain('preagg_sparse');
SELECT 'sparse_4' AS step, status FROM sift.maintain('preagg_sparse');
SELECT 'sparse_5' AS step, status FROM sift.maintain('preagg_sparse');
SELECT 'sparse_6' AS step, status FROM sift.maintain('preagg_sparse');

SELECT 'dense_1' AS step, status FROM sift.maintain('preagg_day');
SELECT 'dense_2' AS step, status FROM sift.maintain('preagg_day');
SELECT 'dense_3' AS step, status FROM sift.maintain('preagg_day');
SELECT 'dense_4' AS step, status FROM sift.maintain('preagg_day');
SELECT 'dense_5' AS step, status FROM sift.maintain('preagg_day');
SELECT 'dense_6' AS step, status FROM sift.maintain('preagg_day');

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
  sp_pre record;
  sp_post record;
  dn_pre record;
  dn_post record;
BEGIN
  SELECT * INTO sp_pre FROM pre_idle WHERE rel = 'preagg_sparse';
  SELECT * INTO sp_post FROM post_idle WHERE rel = 'preagg_sparse';
  SELECT * INTO dn_pre FROM pre_idle WHERE rel = 'preagg_day';
  SELECT * INTO dn_post FROM post_idle WHERE rel = 'preagg_day';

  IF sp_post.size_bytes >= sp_pre.size_bytes THEN
    RAISE EXCEPTION 'CONTROL FAILED: preagg_sparse did not shrink (pre_size=% post_size=% post_free=%)',
      sp_pre.size_bytes, sp_post.size_bytes, sp_post.free_bytes;
  END IF;

  IF dn_post.size_bytes >= dn_pre.size_bytes THEN
    RAISE EXCEPTION 'DENSE TAIL DID NOT SHRINK: size % -> %, free % -> % (% pct), reusable % -> %',
      dn_pre.size_bytes, dn_post.size_bytes, dn_pre.free_bytes, dn_post.free_bytes,
      round(100.0 * dn_post.free_bytes / dn_post.size_bytes, 1),
      dn_pre.reusable_bytes, dn_post.reusable_bytes;
  END IF;

  IF 100.0 * dn_post.free_bytes / dn_post.size_bytes >= 10.0 THEN
    RAISE EXCEPTION 'DENSE TAIL FREE PCT TOO HIGH: size % -> %, free % -> % (% pct), reusable % -> %',
      dn_pre.size_bytes, dn_post.size_bytes, dn_pre.free_bytes, dn_post.free_bytes,
      round(100.0 * dn_post.free_bytes / dn_post.size_bytes, 1),
      dn_pre.reusable_bytes, dn_post.reusable_bytes;
  END IF;
END $$;

DROP TABLE facts_sparse, facts;
DROP EXTENSION pg_sift;
