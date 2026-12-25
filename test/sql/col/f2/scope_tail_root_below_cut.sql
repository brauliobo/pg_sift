--
-- Rewriting a scope root during tail relocation prefers extents below the cut
-- and tracks the rewritten root on the uncommitted guard.
--
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE strbc_mem (
  entity_id int NOT NULL,
  scope_id int NOT NULL,
  active bool NOT NULL
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX strbc_mem_pair ON strbc_mem (entity_id, scope_id) WHERE active;
INSERT INTO strbc_mem SELECT g, ((g - 1) / 10) + 1, true FROM generate_series(1, 6000) g;

CREATE TABLE strbc_facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  ts date NOT NULL,
  k1 int NOT NULL,
  k2 int NOT NULL,
  val int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO strbc_facts
SELECT i, (i % 6000) + 1, DATE '2024-01-01' + (i % 180), (i % 6) + 1, (i % 4) + 1, (i % 100) + 1
-- span multiple granules and fill the tail above the routing threshold
FROM generate_series(1, 120000) i;

VACUUM (FREEZE, ANALYZE) strbc_facts, strbc_mem;

CREATE INDEX strbc_facts_col ON strbc_facts USING sift_col (id, entity_id, ts, k1, k2, val)
  WITH (key_order='entity_id, ts', preagg='off', track_changes='ctid');

CREATE INDEX strbc_scope ON strbc_facts USING sift_scope (entity_id, ts)
  WITH (base='strbc_facts_col', pairs='strbc_mem(entity_id, scope_id) using strbc_mem_pair', dims='k1, k2', measures='val', refresh='manual');

-- Drive a few 1-row updates and check the scope shrinks and stays clean.
INSERT INTO strbc_facts VALUES (900001, 1, DATE '2024-06-01', 1, 1, 50);
SELECT sift.maintain('strbc_facts_col') \g /dev/null
SELECT * FROM sift.maintain('strbc_scope') \g /dev/null

INSERT INTO strbc_facts VALUES (900002, 11, DATE '2024-06-01', 1, 1, 50);
SELECT sift.maintain('strbc_facts_col') \g /dev/null
SELECT * FROM sift.maintain('strbc_scope') \g /dev/null

DELETE FROM strbc_facts WHERE id = 900001;
SELECT sift.maintain('strbc_facts_col') \g /dev/null
SELECT * FROM sift.maintain('strbc_scope') \g /dev/null

INSERT INTO strbc_facts VALUES (900004, 31, DATE '2024-06-01', 1, 1, 50);
SELECT sift.maintain('strbc_facts_col') \g /dev/null
SELECT blocks_after <= blocks_before AS shrunk_or_held FROM sift.maintain('strbc_scope');

SELECT * FROM sift.check('strbc_scope');

-- Rolled-back maintenance leaves sift.check clean.
BEGIN;
INSERT INTO strbc_facts VALUES (900003, 21, DATE '2024-06-01', 1, 1, 50);
SELECT sift.maintain('strbc_facts_col') \g /dev/null
SELECT * FROM sift.maintain('strbc_scope') \g /dev/null
ROLLBACK;

SELECT * FROM sift.check('strbc_scope');

DROP TABLE strbc_facts, strbc_mem CASCADE;
DROP EXTENSION pg_sift;
