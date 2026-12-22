-- Verify that after a REPEATABLE READ snapshot pins quarantine and an empty
-- tail metadata slab past EOF on a sift_scope index, the first post-snapshot
-- sift.maintain() drops the tail slab, relocates the live tail, and shrinks
-- below 20% free without extending the relation.

CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS dblink;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE sps_ents (eid int NOT NULL, g1 int NOT NULL, PRIMARY KEY (eid, g1));
INSERT INTO sps_ents SELECT g, g % 100 FROM generate_series(1, 500) g;

CREATE TABLE sps_facts (
  id bigint PRIMARY KEY,
  eid int NOT NULL,
  d1 date NOT NULL,
  c1 int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO sps_facts
SELECT g, (g % 500) + 1, DATE '2025-01-01' + (g % 180), g % 100
FROM generate_series(1, 30000) g;

CREATE INDEX sps_col ON sps_facts USING sift_col (eid, d1, c1);
CREATE INDEX sps_scope ON sps_facts USING sift_scope (eid, d1)
  WITH (base = 'sps_col', pairs = 'sps_ents(eid, g1)', measures = 'c1');

SELECT dblink_connect(
  'sps_snap',
  format('dbname=%L user=%L port=%L host=%L',
         current_database(),
         current_user,
         current_setting('port'),
         split_part(current_setting('unix_socket_directories'), ',', 1))
) = 'OK' AS connected;
SELECT dblink_exec('sps_snap', 'BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ') = 'BEGIN' AS snap_begun;
SELECT cnt FROM dblink('sps_snap', 'SELECT count(*) FROM sps_facts') AS t(cnt bigint);

INSERT INTO sps_facts SELECT 100000 + g, (g % 500) + 1, DATE '2025-01-01' + (g % 180), g % 100 FROM generate_series(1, 6000) g;
SELECT status FROM sift.maintain('sps_col');
SELECT status FROM sift.maintain('sps_scope');
INSERT INTO sps_facts SELECT 110000 + g, (g % 500) + 1, DATE '2025-01-01' + (g % 180), g % 100 FROM generate_series(1, 6000) g;
SELECT status FROM sift.maintain('sps_col');
SELECT status FROM sift.maintain('sps_scope');
INSERT INTO sps_facts SELECT 120000 + g, (g % 500) + 1, DATE '2025-01-01' + (g % 180), g % 100 FROM generate_series(1, 6000) g;
SELECT status FROM sift.maintain('sps_col');
SELECT status FROM sift.maintain('sps_scope');
INSERT INTO sps_facts SELECT 130000 + g, (g % 500) + 1, DATE '2025-01-01' + (g % 180), g % 100 FROM generate_series(1, 6000) g;
SELECT status FROM sift.maintain('sps_col');
SELECT status FROM sift.maintain('sps_scope');

CREATE TEMP TABLE sps_pre AS
SELECT relation_blocks AS blocks_before, pending_blocks, reusable_blocks
FROM sift.space('sps_scope');

SELECT pending_blocks > 0 AS pinned_quarantine,
       reusable_blocks = 0 AS no_reusable_while_pinned
FROM sps_pre;

SELECT dblink_exec('sps_snap', 'COMMIT') = 'COMMIT' AS snap_committed;
SELECT dblink_disconnect('sps_snap') = 'OK' AS snap_closed;

SELECT status FROM sift.maintain('sps_scope');

SELECT sp.relation_blocks < pre.blocks_before AS shrank_on_first_maintain,
       sp.pending_blocks = 0 AS quarantine_cleared,
       st.free_bytes * 100 <= GREATEST(st.size_bytes, 1) * 20 AS free_within_budget
FROM sps_pre pre,
     sift.space('sps_scope') sp,
     sift.status('sps_scope') st;

SELECT count(*) AS scope_check_problems FROM sift.check('sps_scope', true);
SELECT sift.verify('sps_col', true) IS NOT NULL AS col_verified;

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE sps_idx_res ON COMMIT DROP AS
SELECT e.g1, f.d1, sum(f.c1) AS tot
FROM sps_facts f JOIN sps_ents e ON e.eid = f.eid
WHERE e.g1 IN (1, 2, 3)
GROUP BY e.g1, f.d1;

SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = off;
CREATE TEMP TABLE sps_seq_res ON COMMIT DROP AS
SELECT e.g1, f.d1, sum(f.c1) AS tot
FROM sps_facts f JOIN sps_ents e ON e.eid = f.eid
WHERE e.g1 IN (1, 2, 3)
GROUP BY e.g1, f.d1;

SELECT (SELECT count(*) FROM (SELECT * FROM sps_idx_res EXCEPT ALL SELECT * FROM sps_seq_res) d1)
     + (SELECT count(*) FROM (SELECT * FROM sps_seq_res EXCEPT ALL SELECT * FROM sps_idx_res) d2) AS parity_diff;
COMMIT;

DROP TABLE sps_facts CASCADE;
DROP TABLE sps_ents CASCADE;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift CASCADE;
