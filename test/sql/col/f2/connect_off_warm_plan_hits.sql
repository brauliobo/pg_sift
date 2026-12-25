-- Warm planning must not open or scan connect=off ctid scope journal indexes
-- (neither pre-created nor sift_scope-managed), keeping warm journal buffer hits at 0
-- while preserving exact query parity and sift_scope journal discovery.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.test_create_format1 = off;

CREATE TABLE mem2 (
    ent_id int NOT NULL,
    g_id int NOT NULL,
    deleted_at timestamptz
);

INSERT INTO mem2 (ent_id, g_id, deleted_at)
SELECT 1 + (g % 3000), 1 + (g % 200), NULL
FROM generate_series(1, 30000) g;

CREATE INDEX mem2_bt ON mem2 (g_id, ent_id) WHERE deleted_at IS NULL;
CREATE INDEX mem2_journal ON mem2 USING sift_col (ent_id, g_id)
WITH (track_changes = ctid, connect = off, key_columns = auto);

VACUUM ANALYZE mem2;

-- Warm relcache & shared buffers (2 full EXPLAIN passes, zero writes)
EXPLAIN (COSTS OFF) SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND g_id = 1 AND ent_id > 100;
EXPLAIN (COSTS OFF) SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND g_id = 1 AND ent_id > 100;

SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot();
SELECT
    COALESCE(MAX(idx_blks_hit + idx_blks_read) FILTER (WHERE indexrelname = 'mem2_journal'), 0) AS b_journal,
    COALESCE(MAX(idx_blks_hit + idx_blks_read) FILTER (WHERE indexrelname = 'mem2_bt'), 0) AS b_bt
FROM pg_statio_user_indexes \gset

EXPLAIN (COSTS OFF) SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND g_id = 1 AND ent_id > 100;

SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot();
SELECT
    (COALESCE(MAX(idx_blks_hit + idx_blks_read) FILTER (WHERE indexrelname = 'mem2_journal'), 0) - :b_journal) AS warm_journal_hits_on,
    (COALESCE(MAX(idx_blks_hit + idx_blks_read) FILTER (WHERE indexrelname = 'mem2_bt'), 0) - :b_bt) AS warm_bt_hits_on
FROM pg_statio_user_indexes;

-- Also verify with sift.enable_col_scan = off and sift.enable_agg = off
SET sift.enable_col_scan = off;
SET sift.enable_agg = off;

SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot();
SELECT
    COALESCE(MAX(idx_blks_hit + idx_blks_read) FILTER (WHERE indexrelname = 'mem2_journal'), 0) AS b_journal_off,
    COALESCE(MAX(idx_blks_hit + idx_blks_read) FILTER (WHERE indexrelname = 'mem2_bt'), 0) AS b_bt_off
FROM pg_statio_user_indexes \gset

EXPLAIN (COSTS OFF) SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND g_id = 1 AND ent_id > 100;

SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot();
SELECT
    (COALESCE(MAX(idx_blks_hit + idx_blks_read) FILTER (WHERE indexrelname = 'mem2_journal'), 0) - :b_journal_off) AS warm_journal_hits_off,
    (COALESCE(MAX(idx_blks_hit + idx_blks_read) FILTER (WHERE indexrelname = 'mem2_bt'), 0) - :b_bt_off) AS warm_bt_hits_off
FROM pg_statio_user_indexes;

RESET sift.enable_col_scan;
RESET sift.enable_agg;

-- Bidirectional EXCEPT ALL parity (sift.enable_col_scan ON vs OFF)
BEGIN;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE _res_on ON COMMIT DROP AS
SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND g_id = 1 AND ent_id > 100;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE _res_off ON COMMIT DROP AS
SELECT ent_id FROM mem2 WHERE deleted_at IS NULL AND g_id = 1 AND ent_id > 100;
SELECT
    (SELECT count(*) FROM (TABLE _res_on EXCEPT ALL TABLE _res_off) x) AS parity_fwd,
    (SELECT count(*) FROM (TABLE _res_off EXCEPT ALL TABLE _res_on) x) AS parity_rev;
COMMIT;

DROP TABLE mem2;
DROP EXTENSION pg_sift;
