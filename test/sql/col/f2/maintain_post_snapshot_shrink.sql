-- Under a pinned REPEATABLE READ snapshot, sift_col settle_due must respect
-- quarantine backpressure instead of flushing L0 slabs into EOF, and the first
-- post-snapshot sift.maintain() must release quarantine, relocate the tail,
-- and converge reusable free space <= 20% in a single pass.
\set ON_ERROR_STOP on
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS dblink;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

DROP TABLE IF EXISTS facts CASCADE;
CREATE TABLE facts (id bigint PRIMARY KEY, k1 int NOT NULL, c1 text NOT NULL)
    WITH (autovacuum_enabled = off);

INSERT INTO facts
SELECT g, g % 100, md5(g::text) || md5((g * 7)::text)
FROM generate_series(1, 20000) g;

CREATE INDEX col_idx ON facts USING sift_col (k1, id, c1);

SELECT dblink_connect(
    'snap',
    format('host=%L port=%L dbname=%L user=%L',
           split_part(current_setting('unix_socket_directories'), ',', 1),
           current_setting('port'),
           current_database(),
           current_user)
) = 'OK' AS connected;
SELECT dblink_exec('snap', 'BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ') = 'BEGIN' AS snap_started;
SELECT cnt = 20000 AS snap_rows
FROM dblink('snap', 'SELECT count(*) FROM facts') AS t(cnt bigint);

CREATE TEMP TABLE _bp_trace (step int, promoted int, blocks_after int, status text);

INSERT INTO facts SELECT 102000 + g, g % 100, md5((2000+g)::text) || md5((7000+g)::text) FROM generate_series(1, 1000) g;
INSERT INTO _bp_trace SELECT 1, promoted, blocks_after, status FROM sift.maintain('col_idx');
INSERT INTO facts SELECT 104000 + g, g % 100, md5((4000+g)::text) || md5((14000+g)::text) FROM generate_series(1, 1000) g;
INSERT INTO _bp_trace SELECT 2, promoted, blocks_after, status FROM sift.maintain('col_idx');
INSERT INTO facts SELECT 106000 + g, g % 100, md5((6000+g)::text) || md5((21000+g)::text) FROM generate_series(1, 1000) g;
INSERT INTO _bp_trace SELECT 3, promoted, blocks_after, status FROM sift.maintain('col_idx');
INSERT INTO facts SELECT 108000 + g, g % 100, md5((8000+g)::text) || md5((28000+g)::text) FROM generate_series(1, 1000) g;
INSERT INTO _bp_trace SELECT 4, promoted, blocks_after, status FROM sift.maintain('col_idx');
INSERT INTO facts SELECT 110000 + g, g % 100, md5((10000+g)::text) || md5((35000+g)::text) FROM generate_series(1, 1000) g;
INSERT INTO _bp_trace SELECT 5, promoted, blocks_after, status FROM sift.maintain('col_idx');
INSERT INTO facts SELECT 112000 + g, g % 100, md5((12000+g)::text) || md5((42000+g)::text) FROM generate_series(1, 1000) g;
INSERT INTO _bp_trace SELECT 6, promoted, blocks_after, status FROM sift.maintain('col_idx');
INSERT INTO facts SELECT 114000 + g, g % 100, md5((14000+g)::text) || md5((49000+g)::text) FROM generate_series(1, 1000) g;
INSERT INTO _bp_trace SELECT 7, promoted, blocks_after, status FROM sift.maintain('col_idx');
INSERT INTO facts SELECT 116000 + g, g % 100, md5((16000+g)::text) || md5((56000+g)::text) FROM generate_series(1, 1000) g;
INSERT INTO _bp_trace SELECT 8, promoted, blocks_after, status FROM sift.maintain('col_idx');
INSERT INTO facts SELECT 118000 + g, g % 100, md5((18000+g)::text) || md5((63000+g)::text) FROM generate_series(1, 1000) g;
INSERT INTO _bp_trace SELECT 9, promoted, blocks_after, status FROM sift.maintain('col_idx');
INSERT INTO facts SELECT 120000 + g, g % 100, md5((20000+g)::text) || md5((70000+g)::text) FROM generate_series(1, 1000) g;
INSERT INTO _bp_trace SELECT 10, promoted, blocks_after, status FROM sift.maintain('col_idx');
INSERT INTO facts SELECT 122000 + g, g % 100, md5((22000+g)::text) || md5((77000+g)::text) FROM generate_series(1, 1000) g;
INSERT INTO _bp_trace SELECT 11, promoted, blocks_after, status FROM sift.maintain('col_idx');
INSERT INTO facts SELECT 124000 + g, g % 100, md5((24000+g)::text) || md5((84000+g)::text) FROM generate_series(1, 1000) g;
INSERT INTO _bp_trace SELECT 12, promoted, blocks_after, status FROM sift.maintain('col_idx');

-- Once quarantine backpressure engages, settle_due must stop promoting slabs.
SELECT bool_or(status = 'more') AS bp_engaged,
       coalesce(sum(promoted) FILTER (WHERE step > (SELECT min(step) FROM _bp_trace WHERE status = 'more')), 0) = 0 AS no_slab_flush_under_bp
FROM _bp_trace;

SELECT dblink_exec('snap', 'COMMIT') = 'COMMIT' AS snap_committed;
SELECT dblink_disconnect('snap') = 'OK' AS disconnected;

-- Single post-snapshot maintain must release quarantine and converge <= 20% free.
SELECT blocks_after < blocks_before AS shrunk_in_one_pass,
       status = 'done' AS maint_done
FROM sift.maintain('col_idx');

SELECT st.free_bytes::numeric / GREATEST(st.size_bytes, 1) <= 0.20 AS free_pct_ok,
       sp.pending_blocks = 0 AS no_pending,
       st.l0_parts = 0 AS no_l0
FROM sift.status('col_idx') st, sift.space('col_idx') sp;

SELECT count(*) = 0 AS check_ok FROM sift.check('col_idx', true);
SELECT sift.verify('col_idx', true) IS NOT NULL AS verify_ok;

CREATE TEMP TABLE _idx_res AS
SELECT id, k1, c1 FROM facts WHERE k1 IN (1, 2, 3);

SET enable_indexscan = off;
SET enable_bitmapscan = off;
CREATE TEMP TABLE _seq_res AS
SELECT id, k1, c1 FROM facts WHERE k1 IN (1, 2, 3);
RESET enable_indexscan;
RESET enable_bitmapscan;

SELECT count(*) = 0 AS parity_ok FROM (
    (SELECT * FROM _idx_res EXCEPT ALL SELECT * FROM _seq_res)
    UNION ALL
    (SELECT * FROM _seq_res EXCEPT ALL SELECT * FROM _idx_res)
) d;

DROP TABLE facts CASCADE;
DROP EXTENSION dblink, pg_sift;
