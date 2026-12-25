-- Already-bloated sift_col indexes (>= SIFT_TAIL_RELOCATE_PCT reusable free
-- space, no active snapshots) must still run tail relocation during
-- sift.maintain() when an unmerged L0 part is present (total_l0 > 0), instead
-- of letting append_work suppress shrinking indefinitely.
\set ON_ERROR_STOP on
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

-- Case 1: plain sift_col
DROP TABLE IF EXISTS facts_a CASCADE;
CREATE TABLE facts_a (
    id int NOT NULL,
    k1 int NOT NULL,
    d1 date NOT NULL,
    c1 int NOT NULL,
    val text NOT NULL
) WITH (autovacuum_enabled = off);

CREATE INDEX col_idx_a ON facts_a USING sift_col (d1, id, k1, c1, val)
    WITH (key_order = 'd1, id', preagg = 'off');

INSERT INTO facts_a SELECT g, g, DATE '2025-01-01', g % 100, repeat(md5(g::text), 4) FROM generate_series(1, 16384) g;
SELECT * FROM sift.maintain('col_idx_a') \g /dev/null
INSERT INTO facts_a SELECT 20000 + g, g, DATE '2025-01-01', g % 100, repeat(md5((20000 + g)::text), 4) FROM generate_series(1, 16384) g;
SELECT * FROM sift.maintain('col_idx_a') \g /dev/null
INSERT INTO facts_a SELECT 40000 + g, g, DATE '2025-01-01', g % 100, repeat(md5((40000 + g)::text), 4) FROM generate_series(1, 16384) g;
SELECT * FROM sift.maintain('col_idx_a') \g /dev/null
INSERT INTO facts_a SELECT 60000 + g, g, DATE '2025-01-01', g % 100, repeat(md5((60000 + g)::text), 4) FROM generate_series(1, 16384) g;
SELECT * FROM sift.maintain('col_idx_a') \g /dev/null
INSERT INTO facts_a SELECT 80000 + g, g, DATE '2025-01-01', g % 100, repeat(md5((80000 + g)::text), 4) FROM generate_series(1, 16384) g;
SELECT * FROM sift.maintain('col_idx_a') \g /dev/null
INSERT INTO facts_a SELECT 100000 + g, g, DATE '2025-01-01', g % 100, repeat(md5((100000 + g)::text), 4) FROM generate_series(1, 16384) g;
SELECT * FROM sift.maintain('col_idx_a') \g /dev/null

SELECT free_bytes::numeric / GREATEST(size_bytes, 1) >= 0.30 AS pre_bloated,
       reusable_bytes >= 32 * 8192 AS pre_reusable_ok
FROM sift.status('col_idx_a');

-- Insert 1 row so maintain() promotes an unmerged L0 part (l0_parts = 1).
INSERT INTO facts_a VALUES (999999, 1, DATE '2025-01-01', 1, repeat(md5('999999'), 4));

SELECT blocks_after < blocks_before AS shrunk_with_l0,
       status = 'done' AS maint_done
FROM sift.maintain('col_idx_a');

SELECT l0_parts >= 1 AS has_l0,
       free_bytes::numeric / GREATEST(size_bytes, 1) <= 0.20 AS free_pct_ok
FROM sift.status('col_idx_a');

SELECT count(*) = 0 AS check_ok FROM sift.check('col_idx_a', true);

SET enable_seqscan = off;
CREATE TEMP TABLE idx_a AS
    SELECT d1, count(*)::bigint AS cnt, sum(c1)::bigint AS s FROM facts_a GROUP BY d1;
RESET enable_seqscan;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
CREATE TEMP TABLE seq_a AS
    SELECT d1, count(*)::bigint AS cnt, sum(c1)::bigint AS s FROM facts_a GROUP BY d1;
RESET enable_indexscan;
RESET enable_bitmapscan;

SELECT count(*) = 0 AS parity_ok FROM (
    (SELECT * FROM idx_a EXCEPT ALL SELECT * FROM seq_a)
    UNION ALL
    (SELECT * FROM seq_a EXCEPT ALL SELECT * FROM idx_a)
) d;

DROP TABLE facts_a CASCADE;

-- Case 2: journal sift_col (track_changes = 'ctid')
DROP TABLE IF EXISTS facts_b CASCADE;
CREATE TABLE facts_b (
    id int NOT NULL,
    k1 int NOT NULL,
    d1 date NOT NULL,
    c1 int NOT NULL,
    val text NOT NULL
) WITH (autovacuum_enabled = off);

CREATE INDEX col_idx_b ON facts_b USING sift_col (d1, id, k1, c1, val)
    WITH (key_order = 'd1, id', preagg = 'off', track_changes = 'ctid');

INSERT INTO facts_b SELECT g, g, DATE '2025-01-01', g % 100, repeat(md5(g::text), 4) FROM generate_series(1, 16384) g;
SELECT * FROM sift.maintain('col_idx_b') \g /dev/null
INSERT INTO facts_b SELECT 20000 + g, g, DATE '2025-01-01', g % 100, repeat(md5((20000 + g)::text), 4) FROM generate_series(1, 16384) g;
SELECT * FROM sift.maintain('col_idx_b') \g /dev/null
INSERT INTO facts_b SELECT 40000 + g, g, DATE '2025-01-01', g % 100, repeat(md5((40000 + g)::text), 4) FROM generate_series(1, 16384) g;
SELECT * FROM sift.maintain('col_idx_b') \g /dev/null
INSERT INTO facts_b SELECT 60000 + g, g, DATE '2025-01-01', g % 100, repeat(md5((60000 + g)::text), 4) FROM generate_series(1, 16384) g;
SELECT * FROM sift.maintain('col_idx_b') \g /dev/null
INSERT INTO facts_b SELECT 80000 + g, g, DATE '2025-01-01', g % 100, repeat(md5((80000 + g)::text), 4) FROM generate_series(1, 16384) g;
SELECT * FROM sift.maintain('col_idx_b') \g /dev/null
INSERT INTO facts_b SELECT 100000 + g, g, DATE '2025-01-01', g % 100, repeat(md5((100000 + g)::text), 4) FROM generate_series(1, 16384) g;
SELECT * FROM sift.maintain('col_idx_b') \g /dev/null

SELECT free_bytes::numeric / GREATEST(size_bytes, 1) >= 0.30 AS j_pre_bloated,
       reusable_bytes >= 32 * 8192 AS j_pre_reusable_ok
FROM sift.status('col_idx_b');

INSERT INTO facts_b VALUES (999999, 1, DATE '2025-01-01', 1, repeat(md5('999999'), 4));

SELECT blocks_after < blocks_before AS j_shrunk_with_l0,
       status = 'done' AS j_maint_done
FROM sift.maintain('col_idx_b');

SELECT l0_parts >= 1 AS j_has_l0,
       free_bytes::numeric / GREATEST(size_bytes, 1) <= 0.20 AS j_free_pct_ok
FROM sift.status('col_idx_b');

SELECT count(*) = 0 AS j_check_ok FROM sift.check('col_idx_b', true);

DROP TABLE facts_b CASCADE;
DROP EXTENSION pg_sift;
