-- INSERT ... ON CONFLICT on a table with a partial/expression unique index stages rows instead of flushing per row, keeping WAL <= 3x twin table and dead_rows = 0 on conflicted rows.
CREATE EXTENSION IF NOT EXISTS pg_sift CASCADE;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE events (k int, v text, label text, status int) USING sift_table WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX events_uk ON events (lower(label)) WHERE status = 1;

CREATE TABLE events_twin (k int, v text, label text UNIQUE, status int) USING sift_table WITH (autovacuum_enabled = false);

-- Warm up both relations with one row so block 0 init does not skew WAL comparison.
INSERT INTO events VALUES (0, 'seed', 'seed_0', 1);
INSERT INTO events_twin VALUES (0, 'seed', 'seed_0', 1);

SELECT pg_current_wal_lsn() AS lsn_t0 \gset
INSERT INTO events_twin SELECT g, repeat('x', 200), 'Item_' || g, 1 FROM generate_series(1, 2000) g ON CONFLICT DO NOTHING;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'lsn_t0'::pg_lsn)::bigint AS wal_twin \gset

SELECT pg_current_wal_lsn() AS lsn_s0 \gset
INSERT INTO events SELECT g, repeat('x', 200), 'Item_' || g, 1 FROM generate_series(1, 2000) g ON CONFLICT DO NOTHING;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'lsn_s0'::pg_lsn)::bigint AS wal_sift \gset

SELECT (:wal_sift <= 3 * :wal_twin) AS insert_wal_bounded;

-- 2,000 conflicted rows via ON CONFLICT DO NOTHING leave 0 dead rows and stay within 3x twin WAL.
SELECT pg_current_wal_lsn() AS lsn_tc0 \gset
INSERT INTO events_twin SELECT g + 2000, repeat('x', 200), 'Item_' || g, 1 FROM generate_series(1, 2000) g ON CONFLICT DO NOTHING;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'lsn_tc0'::pg_lsn)::bigint AS wal_twin_conf \gset

SELECT pg_current_wal_lsn() AS lsn_sc0 \gset
INSERT INTO events SELECT g + 2000, repeat('x', 200), 'ITEM_' || g, 1 FROM generate_series(1, 2000) g ON CONFLICT DO NOTHING;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'lsn_sc0'::pg_lsn)::bigint AS wal_sift_conf \gset

SELECT dead_rows = 0 AS zero_dead_space FROM sift.space('events');
SELECT coalesce(sum(dead_rows), 0) = 0 AS zero_dead_parts FROM sift.parts('events');
SELECT (:wal_sift_conf <= 3 * GREATEST(:wal_twin_conf, 4096)) AS conflict_wal_bounded;
SELECT count(*) AS total_rows FROM events;

-- Rows outside the partial predicate (status = 0) insert freely even with matching lower(label).
INSERT INTO events SELECT g + 5000, 'y', 'ITEM_' || g, 0 FROM generate_series(1, 20) g ON CONFLICT DO NOTHING;
SELECT count(*) AS rows_with_inactive FROM events;

-- DO UPDATE against a conflicted partial/expr key updates correctly.
INSERT INTO events VALUES (9001, 'u', 'ITEM_1', 1) ON CONFLICT (lower(label)) WHERE status = 1 DO UPDATE SET k = EXCLUDED.k, v = EXCLUDED.v;
SELECT k, v, label, status FROM events WHERE lower(label) = 'item_1' AND status = 1;
SELECT count(*) AS bad FROM sift.check('events'::regclass);

DROP TABLE events, events_twin;
DROP EXTENSION pg_sift;
