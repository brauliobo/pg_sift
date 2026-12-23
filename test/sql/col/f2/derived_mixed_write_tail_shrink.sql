-- Already-bloated sift_preagg (>= 30% reusable free space + tail metadata slab)
-- recovers below 20% free on sift.maintain() even when steady single-row live
-- writes precede each maintain() call, rather than starving tail reclamation.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE mixed_tail_facts (
    id int NOT NULL,
    k1 int NOT NULL,
    d1 date NOT NULL,
    c1 int NOT NULL,
    c2 text NOT NULL
) WITH (autovacuum_enabled = off);

-- 160 days * 50 rows -> 160 small parts across metadata slabs
INSERT INTO mixed_tail_facts
SELECT g, g, DATE '2025-01-01' + ((g - 1) / 50), g % 100, md5(g::text)
FROM generate_series(1, 8000) g;

CREATE INDEX mixed_tail_col ON mixed_tail_facts USING sift_col (d1, id, k1, c1, c2)
    WITH (key_order = 'd1, id', time_slice = '1 day', preagg = 'off');

CREATE INDEX mixed_tail_preagg ON mixed_tail_facts USING sift_preagg (k1, c2, d1)
    WITH (base = 'mixed_tail_col', granularity = 'part', measures = 'count(*), sum(c1)', refresh = 'manual');

-- Delete 120 of the 160 days to leave >= 30% reusable free space behind a tail metadata slab
DELETE FROM mixed_tail_facts WHERE d1 < DATE '2025-05-01';
VACUUM mixed_tail_facts;
SELECT status FROM sift.maintain('mixed_tail_col');
SELECT status FROM sift.maintain('mixed_tail_preagg');

CREATE TEMP TABLE pre_state AS
SELECT size_bytes, free_bytes, reusable_bytes,
       round(100.0 * free_bytes / NULLIF(size_bytes, 0), 2) AS free_pct,
       shrink_blocked_by
FROM sift.status('mixed_tail_preagg');

-- Steady 1-row live write before each sift.maintain('mixed_tail_preagg') (3 cycles)
DELETE FROM mixed_tail_facts WHERE id = 6501;
VACUUM mixed_tail_facts;
SELECT status FROM sift.maintain('mixed_tail_preagg');

DELETE FROM mixed_tail_facts WHERE id = 6502;
VACUUM mixed_tail_facts;
SELECT status FROM sift.maintain('mixed_tail_preagg');

DELETE FROM mixed_tail_facts WHERE id = 6503;
VACUUM mixed_tail_facts;
SELECT status FROM sift.maintain('mixed_tail_preagg');

DO $$
DECLARE
    pre_sz bigint;
    pre_free bigint;
    pre_reus bigint;
    pre_pct numeric;
    post_sz bigint;
    post_free bigint;
    post_reus bigint;
    post_pct numeric;
    blocked text;
    chk_cnt bigint;
BEGIN
    SELECT size_bytes, free_bytes, reusable_bytes, free_pct, shrink_blocked_by
    INTO pre_sz, pre_free, pre_reus, pre_pct, blocked
    FROM pre_state;

    IF pre_pct < 30.0 AND pre_pct > 20.0 THEN
        RAISE EXCEPTION 'setup failed: pre_pct=%, blocked=%, size=%, free=%, reusable=%',
            pre_pct, blocked, pre_sz, pre_free, pre_reus;
    END IF;

    SELECT size_bytes, free_bytes, reusable_bytes,
           round(100.0 * free_bytes / NULLIF(size_bytes, 0), 2),
           shrink_blocked_by
    INTO post_sz, post_free, post_reus, post_pct, blocked
    FROM sift.status('mixed_tail_preagg');

    IF blocked IS NOT NULL THEN
        RAISE EXCEPTION 'unexpected shrink_blocked_by=%', blocked;
    END IF;

    IF (pre_pct >= 30.0 AND post_sz >= pre_sz) OR post_pct > 20.0 THEN
        RAISE EXCEPTION
            'mixed live-write maintain failed to shrink bloated preagg: pre=(size=%, free=%, pct=%) -> post=(size=%, free=%, pct=%)',
            pre_sz, pre_free, pre_pct, post_sz, post_free, post_pct;
    END IF;

    SELECT count(*) INTO chk_cnt FROM sift.check('mixed_tail_preagg', true);
    IF chk_cnt <> 0 THEN
        RAISE EXCEPTION 'sift.check returned % problems', chk_cnt;
    END IF;
END $$;

-- Bidirectional EXCEPT ALL parity check (preagg vs seqscan)
SET enable_seqscan = off;
CREATE TEMP TABLE idx_res AS
SELECT d1, count(*)::bigint AS cnt, sum(c1)::bigint AS s FROM mixed_tail_facts GROUP BY d1;
RESET enable_seqscan;

SET enable_indexscan = off;
SET enable_bitmapscan = off;
CREATE TEMP TABLE seq_res AS
SELECT d1, count(*)::bigint AS cnt, sum(c1)::bigint AS s FROM mixed_tail_facts GROUP BY d1;
RESET enable_indexscan;
RESET enable_bitmapscan;

SELECT count(*) AS diff_rows FROM (
    (SELECT * FROM idx_res EXCEPT ALL SELECT * FROM seq_res)
    UNION ALL
    (SELECT * FROM seq_res EXCEPT ALL SELECT * FROM idx_res)
) d;

DROP TABLE mixed_tail_facts CASCADE;
DROP EXTENSION pg_sift CASCADE;
