-- Verify that steady-write sift.maintain() rounds on a sift_scope index
-- relocate non-COW parts (e.g. scope_monthmap) and rehome unpinned tail
-- metadata slabs after a holding snapshot ends, without double-writing
-- current-pass COW parts.

CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS dblink;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE sswr_ents (
  eid int NOT NULL,
  g1 int NOT NULL,
  PRIMARY KEY (eid, g1)
) WITH (autovacuum_enabled = false);
INSERT INTO sswr_ents
SELECT i, (i - 1) % 100 + 1
FROM generate_series(1, 1000) i;

CREATE TABLE sswr_facts (
  id int PRIMARY KEY,
  eid int NOT NULL,
  d1 date NOT NULL,
  c1 int NOT NULL,
  c2 int NOT NULL,
  val int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO sswr_facts
SELECT i,
       (i - 1) % 1000 + 1,
       DATE '2025-01-01' + ((i - 1) % 180),
       (i % 8),
       (i % 4),
       (i % 1000) + 1
FROM generate_series(1, 15000) i;

VACUUM FREEZE sswr_ents, sswr_facts;

CREATE INDEX sswr_col ON sswr_facts USING sift_col (d1, eid, c1, c2, val)
  WITH (key_order = 'd1, eid', time_slice = '30 days', preagg = 'off');

CREATE INDEX sswr_scope ON sswr_facts USING sift_scope (eid, d1)
  WITH (base = 'sswr_col', pairs = 'sswr_ents(eid, g1)', dims = 'c1, c2', measures = 'val');

SELECT dblink_connect(
  'sswr_snap',
  format('dbname=%L user=%L port=%L host=%L',
         current_database(),
         current_user,
         current_setting('port'),
         split_part(current_setting('unix_socket_directories'), ',', 1))
) = 'OK' AS connected;
SELECT dblink_exec('sswr_snap', 'BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ') = 'BEGIN' AS snap_begun;
SELECT s FROM dblink(
  'sswr_snap',
  'SELECT sum(f.val) FROM sswr_facts f JOIN sswr_ents e ON e.eid = f.eid WHERE e.g1 = 1'
) AS t(s bigint);

UPDATE sswr_ents SET g1 = (g1 % 100) + 1 WHERE eid BETWEEN 1 AND 200;
SELECT status FROM sift.maintain('sswr_scope');
UPDATE sswr_ents SET g1 = (g1 % 100) + 1 WHERE eid BETWEEN 201 AND 400;
SELECT status FROM sift.maintain('sswr_scope');
UPDATE sswr_ents SET g1 = (g1 % 100) + 1 WHERE eid BETWEEN 401 AND 600;
SELECT status FROM sift.maintain('sswr_scope');
UPDATE sswr_ents SET g1 = (g1 % 100) + 1 WHERE eid BETWEEN 601 AND 800;
SELECT status FROM sift.maintain('sswr_scope');
UPDATE sswr_ents SET g1 = (g1 % 100) + 1 WHERE eid BETWEEN 801 AND 1000;
SELECT status FROM sift.maintain('sswr_scope');

CREATE TEMP TABLE sswr_pre AS
SELECT relation_blocks AS blocks_before FROM sift.space('sswr_scope');

SELECT dblink_exec('sswr_snap', 'COMMIT') = 'COMMIT' AS snap_committed;
SELECT dblink_disconnect('sswr_snap') = 'OK' AS snap_closed;

-- Round 1: steady-write maintain must drop the post-snapshot tail bloat
-- (relocating the stale non-COW part and rehoming the tail metadata slab)
-- without double-writing current-pass COW parts.
UPDATE sswr_ents SET g1 = (g1 % 100) + 1 WHERE eid = 501;
SELECT status FROM sift.maintain('sswr_scope');

SELECT sp.relation_blocks * 2 < pre.blocks_before AS r1_shrank_below_half,
       st.free_bytes * 100 <= GREATEST(st.size_bytes, 1) * 20 AS r1_low_free_pct
FROM sswr_pre pre,
     sift.space('sswr_scope') sp,
     sift.status('sswr_scope') st;

-- Rounds 2-3: steady-write maintains reuse freed space instead of stranding it.
UPDATE sswr_ents SET g1 = (g1 % 100) + 1 WHERE eid = 502;
SELECT status FROM sift.maintain('sswr_scope');
UPDATE sswr_ents SET g1 = (g1 % 100) + 1 WHERE eid = 503;
SELECT status FROM sift.maintain('sswr_scope');

SELECT sp.relation_blocks * 2 < pre.blocks_before AS r3_stays_compact,
       st.free_bytes * 100 <= GREATEST(st.size_bytes, 1) * 20 AS r3_low_free_pct,
       (SELECT part_gen FROM sift.parts('sswr_scope') WHERE kind = 'immutable')
         < (SELECT max(part_gen) FROM sift.parts('sswr_scope') WHERE kind = 'scope_chunk') AS r3_no_double_write
FROM sswr_pre pre,
     sift.space('sswr_scope') sp,
     sift.status('sswr_scope') st;

SELECT count(*) AS scope_check_problems FROM sift.check('sswr_scope', true);

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE sswr_idx_res ON COMMIT DROP AS
SELECT e.g1, f.c1, count(*) AS cnt, sum(f.val) AS s
FROM sswr_facts f JOIN sswr_ents e ON e.eid = f.eid
WHERE e.g1 BETWEEN 1 AND 10
GROUP BY e.g1, f.c1;

SET LOCAL sift.enable_scan = off;
CREATE TEMP TABLE sswr_heap_res ON COMMIT DROP AS
SELECT e.g1, f.c1, count(*) AS cnt, sum(f.val) AS s
FROM sswr_facts f JOIN sswr_ents e ON e.eid = f.eid
WHERE e.g1 BETWEEN 1 AND 10
GROUP BY e.g1, f.c1;

SELECT (SELECT count(*) FROM (SELECT * FROM sswr_idx_res EXCEPT ALL SELECT * FROM sswr_heap_res) d1)
     + (SELECT count(*) FROM (SELECT * FROM sswr_heap_res EXCEPT ALL SELECT * FROM sswr_idx_res) d2) AS parity_diff;
COMMIT;

DROP TABLE sswr_facts CASCADE;
DROP TABLE sswr_ents CASCADE;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift CASCADE;
