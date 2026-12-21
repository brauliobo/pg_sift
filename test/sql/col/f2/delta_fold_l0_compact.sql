-- High col_delta fold budget exhaustion must not starve L0 compaction,
-- fragment single-input L2 parts, or report status='done' while fold remains.
-- Also verify status/health predicates match executor fold and L0 thresholds.
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '4MB';
SET client_min_messages = warning;

CREATE TABLE fold_t (
    id int PRIMARY KEY,
    kind int NOT NULL,
    payload text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO fold_t
SELECT g, g % 10,
       md5(g::text) || md5((g * 3)::text) || md5((g * 7)::text) || md5((g * 11)::text) ||
       md5((g * 13)::text) || md5((g * 17)::text) || md5((g * 19)::text) || md5((g * 23)::text) ||
       md5((g * 29)::text) || md5((g * 31)::text)
FROM generate_series(1, 130000) g; -- 130k rows create multiple L0/L2 parts so fold budget exhaustion leaves L0 work pending
VACUUM (FREEZE, ANALYZE) fold_t;

CREATE INDEX fold_t_idx ON fold_t USING sift_col (id, kind, payload)
    WITH (key_order = 'id', track_changes = 'id');

-- Create 23 L0 parts (just below SIFT_COMPACT_L0_MAX = 24).
DO $$
DECLARE
    i int;
BEGIN
    FOR i IN 1..23 LOOP
        INSERT INTO fold_t VALUES (300000 + i, 1, 'x');
        PERFORM sift.maintain('fold_t_idx');
    END LOOP;
END $$;

-- Update 10% of rows across all L2 parts to push col_delta pages over the fold threshold.
UPDATE fold_t SET payload = 'u_' || payload WHERE id % 10 = 0;

-- Add a 24th L0 slab so flushing reaches SIFT_COMPACT_L0_MAX = 24.
INSERT INTO fold_t VALUES (300024, 1, 'x');

SELECT l0_parts AS l0_before, l2_parts AS l2_before
FROM sift.status('fold_t_idx') \gset

SELECT status, (merged > 0) AS did_merge
FROM sift.maintain('fold_t_idx');

SELECT l0_parts,
       (l2_parts <= :l2_before) AS l2_not_fragmented,
       (EXISTS (
           SELECT 1 FROM sift.health('fold_t_idx')
           WHERE check_name = 'l0_backlog'
       )) AS has_l0_backlog
FROM sift.status('fold_t_idx');

-- Verify count parity under sift scan vs seqscan.
SELECT count(*) AS sift_count FROM fold_t WHERE id > 0;
SET sift.enable_col_scan = off;
SET enable_bitmapscan = off;
SELECT count(*) AS heap_count FROM fold_t WHERE id > 0;
RESET sift.enable_col_scan;
RESET enable_bitmapscan;

DROP TABLE fold_t;
DROP EXTENSION pg_sift;
