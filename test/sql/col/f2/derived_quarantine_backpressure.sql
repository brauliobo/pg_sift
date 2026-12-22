-- Quarantine backpressure defers steady-state derived refreshes while an older
-- snapshot pins quarantine above the backpressure ratio, keeping relation size
-- and free-space ratio bounded while preserving check/verify and query parity.
\set ON_ERROR_STOP on
CREATE EXTENSION pg_sift;
CREATE EXTENSION dblink;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE dqb_facts (
	id bigint PRIMARY KEY,
	k1 int NOT NULL,
	k2 int NOT NULL,
	c1 bigint NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO dqb_facts
SELECT g, g % 50, g % 20, g % 100
FROM generate_series(1, 20000) g;

CREATE INDEX dqb_col ON dqb_facts USING sift_col (k1, k2, c1);
CREATE INDEX dqb_preagg ON dqb_facts USING sift_preagg (k1, k2) INCLUDE (c1)
	WITH (base = 'dqb_col');

SELECT relation_blocks AS blocks0 FROM sift.space('dqb_preagg') \gset

-- Pin oldest_xmin via a REPEATABLE READ snapshot on a second connection.
SELECT dblink_connect('dqb_snap', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('dqb_snap', 'BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ');
SELECT cnt = 20000 AS snap_pinned
FROM dblink('dqb_snap', 'SELECT count(*) FROM dqb_facts') AS t(cnt bigint);

CREATE TEMP TABLE dqb_steps (cycle int, blocks_before bigint, blocks_after bigint, status text);

UPDATE dqb_facts SET c1 = c1 + 1 WHERE id BETWEEN 1 AND 20;
INSERT INTO dqb_steps SELECT 1, blocks_before, blocks_after, status FROM sift.maintain('dqb_preagg');
UPDATE dqb_facts SET c1 = c1 + 1 WHERE id BETWEEN 21 AND 40;
INSERT INTO dqb_steps SELECT 2, blocks_before, blocks_after, status FROM sift.maintain('dqb_preagg');
UPDATE dqb_facts SET c1 = c1 + 1 WHERE id BETWEEN 41 AND 60;
INSERT INTO dqb_steps SELECT 3, blocks_before, blocks_after, status FROM sift.maintain('dqb_preagg');
UPDATE dqb_facts SET c1 = c1 + 1 WHERE id BETWEEN 61 AND 80;
INSERT INTO dqb_steps SELECT 4, blocks_before, blocks_after, status FROM sift.maintain('dqb_preagg');
UPDATE dqb_facts SET c1 = c1 + 1 WHERE id BETWEEN 81 AND 100;
INSERT INTO dqb_steps SELECT 5, blocks_before, blocks_after, status FROM sift.maintain('dqb_preagg');
UPDATE dqb_facts SET c1 = c1 + 1 WHERE id BETWEEN 101 AND 120;
INSERT INTO dqb_steps SELECT 6, blocks_before, blocks_after, status FROM sift.maintain('dqb_preagg');
UPDATE dqb_facts SET c1 = c1 + 1 WHERE id BETWEEN 121 AND 140;
INSERT INTO dqb_steps SELECT 7, blocks_before, blocks_after, status FROM sift.maintain('dqb_preagg');
UPDATE dqb_facts SET c1 = c1 + 1 WHERE id BETWEEN 141 AND 160;
INSERT INTO dqb_steps SELECT 8, blocks_before, blocks_after, status FROM sift.maintain('dqb_preagg');
UPDATE dqb_facts SET c1 = c1 + 1 WHERE id BETWEEN 161 AND 180;
INSERT INTO dqb_steps SELECT 9, blocks_before, blocks_after, status FROM sift.maintain('dqb_preagg');
UPDATE dqb_facts SET c1 = c1 + 1 WHERE id BETWEEN 181 AND 200;
INSERT INTO dqb_steps SELECT 10, blocks_before, blocks_after, status FROM sift.maintain('dqb_preagg');
UPDATE dqb_facts SET c1 = c1 + 1 WHERE id BETWEEN 201 AND 220;
INSERT INTO dqb_steps SELECT 11, blocks_before, blocks_after, status FROM sift.maintain('dqb_preagg');
UPDATE dqb_facts SET c1 = c1 + 1 WHERE id BETWEEN 221 AND 240;
INSERT INTO dqb_steps SELECT 12, blocks_before, blocks_after, status FROM sift.maintain('dqb_preagg');
UPDATE dqb_facts SET c1 = c1 + 1 WHERE id BETWEEN 241 AND 260;
INSERT INTO dqb_steps SELECT 13, blocks_before, blocks_after, status FROM sift.maintain('dqb_preagg');
UPDATE dqb_facts SET c1 = c1 + 1 WHERE id BETWEEN 261 AND 280;
INSERT INTO dqb_steps SELECT 14, blocks_before, blocks_after, status FROM sift.maintain('dqb_preagg');
UPDATE dqb_facts SET c1 = c1 + 1 WHERE id BETWEEN 281 AND 300;
INSERT INTO dqb_steps SELECT 15, blocks_before, blocks_after, status FROM sift.maintain('dqb_preagg');

-- Capture bounded space metrics while the snapshot still pins quarantine.
SELECT count(*) FILTER (WHERE status = 'deferred') >= 10 AS backpressure_deferred,
       max(blocks_after) <= :blocks0 + 2 AS blocks_bounded
FROM dqb_steps;

SELECT st.free_bytes * 100 <= st.size_bytes * 40 AS free_pct_bounded,
       sp.relation_blocks <= :blocks0 + 2 AS pinned_blocks_bounded
FROM sift.status('dqb_preagg') st
CROSS JOIN sift.space('dqb_preagg') sp;

SELECT dblink_exec('dqb_snap', 'COMMIT');
SELECT dblink_disconnect('dqb_snap');

-- Structural check and exact bidirectional parity even while lagging behind updates.
SELECT count(*) = 0 AS preagg_check_clean FROM sift.check('dqb_preagg', true);
SELECT sift.verify('dqb_col', true) IS NOT NULL AS col_verified;

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE dqb_idx_res ON COMMIT DROP AS
SELECT k1, k2, count(*) AS cnt, sum(c1) AS tot FROM dqb_facts GROUP BY k1, k2;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = off;
CREATE TEMP TABLE dqb_seq_res ON COMMIT DROP AS
SELECT k1, k2, count(*) AS cnt, sum(c1) AS tot FROM dqb_facts GROUP BY k1, k2;
SELECT (SELECT count(*) FROM (SELECT * FROM dqb_idx_res EXCEPT ALL SELECT * FROM dqb_seq_res) a)
     + (SELECT count(*) FROM (SELECT * FROM dqb_seq_res EXCEPT ALL SELECT * FROM dqb_idx_res) b) AS parity_diff_before_catchup;
COMMIT;

-- Once the snapshot releases, maintain catches up cleanly without deferring.
SELECT status FROM sift.maintain('dqb_preagg');
SELECT count(*) = 0 AS preagg_check_after_catchup FROM sift.check('dqb_preagg', true);

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE dqb_idx_res2 ON COMMIT DROP AS
SELECT k1, k2, count(*) AS cnt, sum(c1) AS tot FROM dqb_facts GROUP BY k1, k2;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = off;
CREATE TEMP TABLE dqb_seq_res2 ON COMMIT DROP AS
SELECT k1, k2, count(*) AS cnt, sum(c1) AS tot FROM dqb_facts GROUP BY k1, k2;
SELECT (SELECT count(*) FROM (SELECT * FROM dqb_idx_res2 EXCEPT ALL SELECT * FROM dqb_seq_res2) a)
     + (SELECT count(*) FROM (SELECT * FROM dqb_seq_res2 EXCEPT ALL SELECT * FROM dqb_idx_res2) b) AS parity_diff_after_catchup;
COMMIT;

DROP TABLE dqb_steps, dqb_facts CASCADE;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET sift.async_maintenance;
RESET client_min_messages;
DROP EXTENSION dblink, pg_sift;
