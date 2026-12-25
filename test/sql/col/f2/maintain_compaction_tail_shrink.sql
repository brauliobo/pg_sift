-- Single-pass sift.maintain() on sift_col and sift_table must relocate newly
-- compacted tail parts when reusable free space reaches >= 60% of high_water,
-- and compaction under a pinned snapshot must check quarantine overshoot so
-- free space stays bounded <= 25% while the snapshot holds the horizon.
\set ON_ERROR_STOP on
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS dblink;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

-- Case 1: sift_col DELETE+INSERT churn -> single maintain() converges <= 20% free
DROP TABLE IF EXISTS facts_c CASCADE;
CREATE TABLE facts_c (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    k2 int NOT NULL,
    c1 int NOT NULL,
    val text NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO facts_c
SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text)
FROM generate_series(1, 50000) g;

CREATE INDEX col_idx_c ON facts_c USING sift_col (k1, k2, c1, val);

DELETE FROM facts_c WHERE id BETWEEN 1 AND 4000;
INSERT INTO facts_c SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text) FROM generate_series(50001, 54000) g;
DELETE FROM facts_c WHERE id BETWEEN 4001 AND 8000;
INSERT INTO facts_c SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text) FROM generate_series(54001, 58000) g;
DELETE FROM facts_c WHERE id BETWEEN 8001 AND 12000;
INSERT INTO facts_c SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text) FROM generate_series(58001, 62000) g;
DELETE FROM facts_c WHERE id BETWEEN 12001 AND 16000;
INSERT INTO facts_c SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text) FROM generate_series(62001, 66000) g;
DELETE FROM facts_c WHERE id BETWEEN 16001 AND 20000;
INSERT INTO facts_c SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text) FROM generate_series(66001, 70000) g;
DELETE FROM facts_c WHERE id BETWEEN 20001 AND 24000;
INSERT INTO facts_c SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text) FROM generate_series(70001, 74000) g;
DELETE FROM facts_c WHERE id BETWEEN 24001 AND 28000;
INSERT INTO facts_c SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text) FROM generate_series(74001, 78000) g;
DELETE FROM facts_c WHERE id BETWEEN 28001 AND 32000;
INSERT INTO facts_c SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text) FROM generate_series(78001, 82000) g;
DELETE FROM facts_c WHERE id BETWEEN 32001 AND 36000;
INSERT INTO facts_c SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text) FROM generate_series(82001, 86000) g;
DELETE FROM facts_c WHERE id BETWEEN 36001 AND 40000;
INSERT INTO facts_c SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text) FROM generate_series(86001, 90000) g;

SELECT blocks_after < blocks_before AS col_shrunk,
       status = 'done' AS col_done
FROM sift.maintain('col_idx_c');

SELECT st.free_bytes::numeric / GREATEST(st.size_bytes, 1) <= 0.20 AS col_free_ok,
       sp.pending_blocks = 0 AS col_no_pending
FROM sift.status('col_idx_c') st, sift.space('col_idx_c') sp;

SELECT count(*) = 0 AS col_check_ok FROM sift.check('col_idx_c', true);
DROP TABLE facts_c CASCADE;

-- Case 2: sift_table bulk INSERT -> single maintain() converges <= 20% free
DROP TABLE IF EXISTS tbl_a, facts_ref CASCADE;
CREATE TABLE facts_ref (
    id int NOT NULL,
    k1 int NOT NULL,
    k2 int NOT NULL,
    c1 int NOT NULL,
    val text NOT NULL
);
INSERT INTO facts_ref
SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text)
FROM generate_series(1, 50000) g;

CREATE TABLE tbl_a (
    id int NOT NULL,
    k1 int NOT NULL,
    k2 int NOT NULL,
    c1 int NOT NULL,
    val text NOT NULL
) USING sift_table WITH (autovacuum_enabled = off);
INSERT INTO tbl_a SELECT * FROM facts_ref;

SELECT blocks_after < blocks_before AS tbl_shrunk,
       status = 'done' AS tbl_done
FROM sift.maintain('tbl_a');

SELECT st.free_bytes::numeric / GREATEST(st.size_bytes, 1) <= 0.20 AS tbl_free_ok,
       sp.pending_blocks = 0 AS tbl_no_pending
FROM sift.status('tbl_a') st, sift.space('tbl_a') sp;

SELECT count(*) = 0 AS tbl_check_ok FROM sift.check('tbl_a', true);
SELECT count(*) = 0 AS tbl_parity_ok FROM (
    (SELECT * FROM tbl_a EXCEPT ALL SELECT * FROM facts_ref)
    UNION ALL
    (SELECT * FROM facts_ref EXCEPT ALL SELECT * FROM tbl_a)
) d;
DROP TABLE tbl_a, facts_ref CASCADE;

-- Case 3: pinned REPEATABLE READ snapshot -> compaction overshoot guard keeps free <= 25%
DROP TABLE IF EXISTS facts_p CASCADE;
CREATE TABLE facts_p (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    k2 int NOT NULL,
    c1 int NOT NULL,
    val text NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO facts_p
SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text)
FROM generate_series(1, 30000) g;

CREATE INDEX col_idx_p ON facts_p USING sift_col (k1, k2, c1, val);

SELECT dblink_connect(
    'pin_r',
    format('host=%L port=%L dbname=%L user=%L',
           split_part(current_setting('unix_socket_directories'), ',', 1),
           current_setting('port'),
           current_database(),
           current_user)
) = 'OK' AS pin_connected;
SELECT dblink_exec('pin_r', 'BEGIN ISOLATION LEVEL REPEATABLE READ') = 'BEGIN' AS pin_started;
SELECT cnt > 0 AS pin_read_ok
FROM dblink('pin_r', 'SELECT count(*) FROM facts_p WHERE k1 = 1') AS t(cnt bigint);

DELETE FROM facts_p WHERE id BETWEEN 1 AND 5000;
INSERT INTO facts_p SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text) FROM generate_series(30001, 35000) g;
SELECT * FROM sift.maintain('col_idx_p') \g /dev/null
DELETE FROM facts_p WHERE id BETWEEN 5001 AND 10000;
INSERT INTO facts_p SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text) FROM generate_series(35001, 40000) g;
SELECT * FROM sift.maintain('col_idx_p') \g /dev/null
DELETE FROM facts_p WHERE id BETWEEN 10001 AND 15000;
INSERT INTO facts_p SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text) FROM generate_series(40001, 45000) g;
SELECT * FROM sift.maintain('col_idx_p') \g /dev/null
DELETE FROM facts_p WHERE id BETWEEN 15001 AND 20000;
INSERT INTO facts_p SELECT g, (g % 200), (g % 20), g, md5(g::text) || md5((g * 31)::text) FROM generate_series(45001, 50000) g;
SELECT * FROM sift.maintain('col_idx_p') \g /dev/null

SELECT st.free_bytes::numeric / GREATEST(st.size_bytes, 1) <= 0.25 AS pinned_free_ok
FROM sift.status('col_idx_p') st;

SELECT dblink_exec('pin_r', 'COMMIT') = 'COMMIT' AS pin_committed;
SELECT dblink_disconnect('pin_r') = 'OK' AS pin_disconnected;

SELECT count(*) = 0 AS pin_check_ok FROM sift.check('col_idx_p', true);

DROP TABLE facts_p CASCADE;
DROP EXTENSION dblink, pg_sift;
