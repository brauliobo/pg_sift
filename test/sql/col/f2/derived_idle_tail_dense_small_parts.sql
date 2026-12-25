-- Idle/post-delete sift.maintain() on a bloated sift_preagg index whose tail
-- window is densely packed with small parts (<= 2 data blocks each) relocates
-- those tail parts below the cut and shrinks the file rather than deadlocking
-- when want_data == hw - cut and nparts >= 2.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE dense_tail_facts (
    id int NOT NULL,
    k1 int NOT NULL,
    d1 date NOT NULL,
    c1 int NOT NULL,
    c2 text NOT NULL
) WITH (autovacuum_enabled = off);

-- 64 days * 500 rows (2 data blocks per part in dense_tail_preagg)
INSERT INTO dense_tail_facts
SELECT g, g, DATE '2025-01-01' + ((g - 1) / 500), g % 100, md5(g::text)
FROM generate_series(1, 32000) g;

CREATE INDEX dense_tail_col ON dense_tail_facts USING sift_col (d1, id, k1, c1, c2)
    WITH (key_order = 'd1, id', time_slice = '1 day', preagg = 'off');

CREATE INDEX dense_tail_preagg ON dense_tail_facts USING sift_preagg (k1, c2, d1)
    WITH (base = 'dense_tail_col', granularity = 'part', measures = 'count(*), sum(c1)', refresh = 'manual');

-- Append 64 more days of 2-block parts at high_water so metadata slabs stay below the dense tail
INSERT INTO dense_tail_facts
SELECT 100000 + g, 100000 + g, DATE '2025-03-10' + ((g - 1) / 500), g % 100, md5((100000 + g)::text)
FROM generate_series(1, 32000) g;
SELECT * FROM sift.promote('dense_tail_col') \g /dev/null
SELECT * FROM sift.merge('dense_tail_col', true) \g /dev/null
SELECT status FROM sift.maintain('dense_tail_col');
SELECT status FROM sift.maintain('dense_tail_preagg');
SELECT status FROM sift.maintain('dense_tail_preagg');

CREATE TEMP TABLE peak_state AS
SELECT size_bytes FROM sift.status('dense_tail_preagg');

-- Delete 40 earlier days: frees ~35% of the index in lower blocks while leaving dense 2-block parts at the tail
DELETE FROM dense_tail_facts WHERE d1 < DATE '2025-02-10';
VACUUM dense_tail_facts;
SELECT status FROM sift.maintain('dense_tail_col');
SELECT status FROM sift.maintain('dense_tail_preagg');
SELECT status FROM sift.maintain('dense_tail_preagg');
SELECT status FROM sift.maintain('dense_tail_preagg');

DO $$
DECLARE
    peak_sz bigint;
    post_sz bigint;
    post_free bigint;
    post_pct numeric;
    chk_cnt bigint;
BEGIN
    SELECT size_bytes INTO peak_sz FROM peak_state;

    SELECT size_bytes, free_bytes,
           round(100.0 * free_bytes / NULLIF(size_bytes, 0), 2)
    INTO post_sz, post_free, post_pct
    FROM sift.status('dense_tail_preagg');

    IF post_sz * 100 > peak_sz * 80 OR post_pct > 20.0 THEN
        RAISE EXCEPTION
            'maintain failed to shrink dense small tail parts: peak_sz=%, post=(size=%, free=%, pct=%)',
            peak_sz, post_sz, post_free, post_pct;
    END IF;

    SELECT count(*) INTO chk_cnt FROM sift.check('dense_tail_preagg', true);
    IF chk_cnt <> 0 THEN
        RAISE EXCEPTION 'sift.check returned % problems', chk_cnt;
    END IF;
END $$;

-- Bidirectional EXCEPT ALL parity check (preagg vs seqscan)
SET enable_seqscan = off;
CREATE TEMP TABLE idx_res AS
SELECT d1, count(*)::bigint AS cnt, sum(c1)::bigint AS s FROM dense_tail_facts GROUP BY d1;
RESET enable_seqscan;

SET enable_indexscan = off;
SET enable_bitmapscan = off;
CREATE TEMP TABLE seq_res AS
SELECT d1, count(*)::bigint AS cnt, sum(c1)::bigint AS s FROM dense_tail_facts GROUP BY d1;
RESET enable_indexscan;
RESET enable_bitmapscan;

SELECT count(*) AS diff_rows FROM (
    (SELECT * FROM idx_res EXCEPT ALL SELECT * FROM seq_res)
    UNION ALL
    (SELECT * FROM seq_res EXCEPT ALL SELECT * FROM idx_res)
) d;

DROP TABLE dense_tail_facts CASCADE;
DROP EXTENSION pg_sift CASCADE;
