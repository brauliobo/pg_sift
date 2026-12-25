-- Verify on a single sift_scope index that:
-- (a) post-delete VACUUM followed by idle sift.maintain() rehomes tail
--     metadata slabs and shrinks size_bytes below 20% free, and
-- (b) steady-state 1-row refreshes on the same index do not double-write
--     current-pass COW parts (root_gen < max_cow_gen on every changing round),
-- while keeping sift.check(idx, true) clean and read-back parity exact after
-- every shrink/rehome cycle.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE sits_facts (
  id bigint NOT NULL,
  entity_id int NOT NULL,
  ts date NOT NULL,
  deleted_at timestamptz,
  d1 int NOT NULL,
  d2 int NOT NULL,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE sits_mem (
  entity_id int NOT NULL,
  scope_a int NOT NULL
);
CREATE INDEX sits_mem_pairs ON sits_mem (entity_id, scope_a);

INSERT INTO sits_mem
SELECT e, ((e + k * 7) % 30) + 1
FROM generate_series(1, 100) e
CROSS JOIN generate_series(1, 3) k;

INSERT INTO sits_facts
SELECT g,
       (g % 100) + 1,
       DATE '2024-01-01' + (g % 365),
       NULL,
       g % 10,
       g % 7,
       jsonb_build_object(
         'm', jsonb_build_object(
           'k1', (g % 10)::float8,
           'k2', ((g + 3) % 10)::float8,
           'k3', ((g + 5) % 10)::float8,
           'k4', ((g + 7) % 10)::float8
         )
       )
FROM generate_series(1, 6000) g;

VACUUM sits_facts;

CREATE INDEX sits_col ON sits_facts USING sift_col (id, entity_id, ts, deleted_at, d1, d2, doc)
  WITH (key_order='entity_id, ts', paths='doc.m.* float8');

CREATE INDEX sits_scope ON sits_facts USING sift_scope (entity_id, ts)
  WITH (base=sits_col, pairs='sits_mem(entity_id, scope_a) using sits_mem_pairs', dims='d1, d2', measures='doc.m.*: [6.0, 8.0]')
  WHERE deleted_at IS NULL;

-- Cycle 1: churn + delete + VACUUM + idle maintain() must shrink size_bytes.
INSERT INTO sits_facts
SELECT 6000 + g,
       (g % 100) + 1,
       DATE '2024-01-01' + (g % 365),
       NULL,
       g % 10,
       g % 7,
       jsonb_build_object('m', jsonb_build_object('k1', 4.0, 'k2', 5.0, 'k3', 6.0, 'k4', 7.0))
FROM generate_series(1, 3000) g;
SELECT status FROM sift.maintain('sits_col');
SELECT status FROM sift.maintain('sits_scope');

INSERT INTO sits_facts
SELECT 9000 + g,
       (g % 100) + 1,
       DATE '2024-01-01' + (g % 365),
       NULL,
       g % 10,
       g % 7,
       jsonb_build_object('m', jsonb_build_object('k1', 8.0, 'k2', 9.0, 'k3', 7.0, 'k4', 6.0))
FROM generate_series(1, 3000) g;
SELECT status FROM sift.maintain('sits_col');
SELECT status FROM sift.maintain('sits_scope');

CREATE TEMP TABLE sits_c1_pre AS
SELECT size_bytes, free_bytes, reusable_bytes
FROM sift.status('sits_scope');

DELETE FROM sits_facts WHERE id <= 9000;
VACUUM sits_facts;
SELECT status FROM sift.maintain('sits_col');
SELECT status FROM sift.maintain('sits_scope');

SELECT txid_current() > 0 AS xid1;
SELECT txid_current() > 0 AS xid2;

SELECT i, status FROM generate_series(1, 4) i, sift.maintain('sits_scope');
SELECT txid_current() > 0 AS xid3;
SELECT i, status FROM generate_series(5, 6) i, sift.maintain('sits_scope');

CREATE TEMP TABLE sits_c1_post AS
SELECT size_bytes, free_bytes, reusable_bytes
FROM sift.status('sits_scope');

DO $$
DECLARE
  pre record;
  post record;
BEGIN
  SELECT * INTO pre FROM sits_c1_pre;
  SELECT * INTO post FROM sits_c1_post;
  IF pre.reusable_bytes * 100 < pre.size_bytes * 25 THEN
    RAISE EXCEPTION 'cycle 1 precondition failed: pre_reusable=% pre_size=%', pre.reusable_bytes, pre.size_bytes;
  END IF;
  IF post.size_bytes >= pre.size_bytes OR post.free_bytes * 100 >= post.size_bytes * 20 THEN
    RAISE EXCEPTION 'cycle 1 idle shrink failed: size % -> %, free % -> %, reusable % -> %',
      pre.size_bytes, post.size_bytes, pre.free_bytes, post.free_bytes,
      pre.reusable_bytes, post.reusable_bytes;
  END IF;
END $$;

SELECT pre.size_bytes > post.size_bytes AS c1_shrank,
       post.free_bytes * 100 < post.size_bytes * 20 AS c1_low_free_pct
FROM sits_c1_pre pre, sits_c1_post post;

SELECT * FROM sift.check('sits_scope', true);

-- Full bidirectional read-back parity check after cycle 1.
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE sits_on1 ON COMMIT DROP AS
SELECT f.d1, f.d2, count(*)::bigint AS n,
       round(avg((f.doc->'m'->>'k1')::float8)::numeric, 6) AS avg_k1
FROM sits_facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m.entity_id FROM sits_mem m WHERE m.scope_a = 1)
GROUP BY f.d1, f.d2;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE sits_off1 ON COMMIT DROP AS
SELECT f.d1, f.d2, count(*)::bigint AS n,
       round(avg((f.doc->'m'->>'k1')::float8)::numeric, 6) AS avg_k1
FROM sits_facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m.entity_id FROM sits_mem m WHERE m.scope_a = 1)
GROUP BY f.d1, f.d2;

SELECT (SELECT count(*) FROM (SELECT * FROM sits_on1 EXCEPT ALL SELECT * FROM sits_off1) a)
     + (SELECT count(*) FROM (SELECT * FROM sits_off1 EXCEPT ALL SELECT * FROM sits_on1) b) AS c1_parity_diff;
COMMIT;

-- Steady-state 1-row refreshes must not relocate current-pass COW parts.
CREATE TEMP TABLE sits_steady (
  round int PRIMARY KEY,
  root_gen bigint NOT NULL,
  max_cow_gen bigint NOT NULL
);

INSERT INTO sits_facts VALUES
  (90001, 1, DATE '2024-06-01', NULL, 1, 1, '{"m":{"k1":5.0,"k2":6.0,"k3":7.0,"k4":8.0}}');
SELECT status FROM sift.maintain('sits_col');
SELECT status FROM sift.maintain('sits_scope');
INSERT INTO sits_steady
SELECT 1,
       (SELECT part_gen FROM sift.parts('sits_scope') WHERE kind = 'immutable'),
       (SELECT max(part_gen) FROM sift.parts('sits_scope') WHERE kind <> 'immutable');

INSERT INTO sits_facts VALUES
  (90002, 2, DATE '2024-06-02', NULL, 2, 2, '{"m":{"k1":6.0,"k2":7.0,"k3":8.0,"k4":9.0}}');
SELECT status FROM sift.maintain('sits_col');
SELECT status FROM sift.maintain('sits_scope');
INSERT INTO sits_steady
SELECT 2,
       (SELECT part_gen FROM sift.parts('sits_scope') WHERE kind = 'immutable'),
       (SELECT max(part_gen) FROM sift.parts('sits_scope') WHERE kind <> 'immutable');

INSERT INTO sits_facts VALUES
  (90003, 3, DATE '2024-06-03', NULL, 3, 3, '{"m":{"k1":7.0,"k2":8.0,"k3":9.0,"k4":5.0}}');
SELECT status FROM sift.maintain('sits_col');
SELECT status FROM sift.maintain('sits_scope');
INSERT INTO sits_steady
SELECT 3,
       (SELECT part_gen FROM sift.parts('sits_scope') WHERE kind = 'immutable'),
       (SELECT max(part_gen) FROM sift.parts('sits_scope') WHERE kind <> 'immutable');

SELECT bool_and(root_gen < max_cow_gen) AS steady_no_double_write
FROM sits_steady;

SELECT * FROM sift.check('sits_scope', true);

-- Cycle 2: second churn + delete + VACUUM + idle maintain() + check + parity.
INSERT INTO sits_facts
SELECT 20000 + g,
       (g % 100) + 1,
       DATE '2024-01-01' + (g % 365),
       NULL,
       g % 10,
       g % 7,
       jsonb_build_object('m', jsonb_build_object('k1', 3.0, 'k2', 4.0, 'k3', 5.0, 'k4', 6.0))
FROM generate_series(1, 3000) g;
SELECT status FROM sift.maintain('sits_col');
SELECT status FROM sift.maintain('sits_scope');

DELETE FROM sits_facts WHERE id BETWEEN 9001 AND 12000;
VACUUM sits_facts;
SELECT status FROM sift.maintain('sits_col');
SELECT status FROM sift.maintain('sits_scope');

SELECT txid_current() > 0 AS xid4;
SELECT txid_current() > 0 AS xid5;

SELECT i, status FROM generate_series(1, 4) i, sift.maintain('sits_scope');

SELECT free_bytes * 100 < size_bytes * 20 AS c2_low_free_pct
FROM sift.status('sits_scope');

SELECT * FROM sift.check('sits_scope', true);

-- Full bidirectional read-back parity check after cycle 2.
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE sits_on2 ON COMMIT DROP AS
SELECT f.d1, f.d2, count(*)::bigint AS n,
       round(avg((f.doc->'m'->>'k1')::float8)::numeric, 6) AS avg_k1
FROM sits_facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m.entity_id FROM sits_mem m WHERE m.scope_a = 1)
GROUP BY f.d1, f.d2;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE sits_off2 ON COMMIT DROP AS
SELECT f.d1, f.d2, count(*)::bigint AS n,
       round(avg((f.doc->'m'->>'k1')::float8)::numeric, 6) AS avg_k1
FROM sits_facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m.entity_id FROM sits_mem m WHERE m.scope_a = 1)
GROUP BY f.d1, f.d2;

SELECT (SELECT count(*) FROM (SELECT * FROM sits_on2 EXCEPT ALL SELECT * FROM sits_off2) a)
     + (SELECT count(*) FROM (SELECT * FROM sits_off2 EXCEPT ALL SELECT * FROM sits_on2) b) AS c2_parity_diff;
COMMIT;

DROP TABLE sits_facts CASCADE;
DROP TABLE sits_mem CASCADE;
DROP EXTENSION pg_sift CASCADE;
