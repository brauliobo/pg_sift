-- MergeTree manifest O(1) commit WAL scaling, Format 2.0 -> 2.1 live upgrade,
-- and continuous streaming ingest write-amplification (< 6x) under tiered compaction.
\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

-- 1. O(1) manifest commit WAL bytes at 100 vs 1,000+ parts under Format 2.1 log manifest.
SET sift.test_limits = 'l0_slab_flush_rows=1';
CREATE TABLE facts (id int, entity_id int, metric bigint) USING sift_table WITH (autovacuum_enabled = false);

-- Seed 100 single-part commits.
DO $$
DECLARE b int;
BEGIN
	FOR b IN 1 .. 100 LOOP
		INSERT INTO facts VALUES (b, b % 16, b * 10);
		COMMIT;
	END LOOP;
END $$;

SELECT pg_current_wal_lsn() AS lsn0 \gset
DO $$
DECLARE b int;
BEGIN
	FOR b IN 101 .. 120 LOOP
		INSERT INTO facts VALUES (b, b % 16, b * 10);
		COMMIT;
	END LOOP;
END $$;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'lsn0') AS wal_small \gset

-- Grow past 1,000 parts (~10x part count).
DO $$
DECLARE b int;
BEGIN
	FOR b IN 121 .. 1050 LOOP
		INSERT INTO facts VALUES (b, b % 16, b * 10);
		COMMIT;
	END LOOP;
END $$;

SELECT pg_current_wal_lsn() AS lsn1 \gset
DO $$
DECLARE b int;
BEGIN
	FOR b IN 1051 .. 1070 LOOP
		INSERT INTO facts VALUES (b, b % 16, b * 10);
		COMMIT;
	END LOOP;
END $$;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'lsn1') AS wal_large \gset

SELECT count(*) >= 1000 AS has_many_parts,
       :wal_large < :wal_small * 2.5 AS wal_o1_manifest
FROM sift.parts('facts') WHERE kind = 'immutable';
SELECT count(*) = 1070 AS facts_count_ok, sum(metric) = 5729850 AS facts_sum_ok FROM facts;
SELECT count(*) = 0 AS facts_check_ok FROM sift.check('facts', false, 100);
DROP TABLE facts;
RESET sift.test_limits;

-- 2. Format 2.0 relation: open, DML, live upgrade to 2.1 log manifest, further DML & check.
SET sift.format_version = '2.0';
CREATE TABLE items (id int, entity_id int, metric int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO items SELECT g, g % 10, g % 50 FROM generate_series(1, 500) g;
SELECT major || '.' || minor AS before_upgrade FROM sift.index_format('items');
RESET sift.format_version;
SELECT sift._test_f2_upgrade_format('items', 1, 0);
SELECT major || '.' || minor AS after_upgrade FROM sift.index_format('items');
DO $$
DECLARE b int;
BEGIN
	FOR b IN 1 .. 80 LOOP
		INSERT INTO items VALUES (500 + b, b % 10, b % 50);
		COMMIT;
	END LOOP;
END $$;
DELETE FROM items WHERE id <= 50;
SELECT count(*) = 530 AS items_count_ok FROM items;
SELECT count(*) = 0 AS items_check_ok FROM sift.check('items', false, 100);
DROP TABLE items;

-- 3. Continuous streaming ingest write-amplification < 6x (tiered compaction, no O(N^2) L2 rewrite).
CREATE TABLE metrics (id bigint, entity_id int, dim_id int, val bigint) WITH (autovacuum_enabled = false);
CREATE INDEX metrics_idx ON metrics USING sift_col (id, entity_id, dim_id, val) WITH (key_order = 'entity_id, id');
SELECT (sift._test_f2_compact_stats(true)).calls >= 0 AS reset_stats;

DO $$
DECLARE b int;
BEGIN
	FOR b IN 0 .. 23 LOOP
		INSERT INTO metrics
		SELECT b * 1024 + g, 1 + (g % 200), g % 12, (b * 1024 + g) % 1000
		FROM generate_series(1, 1024) g;
		COMMIT;
		IF (b + 1) % 4 = 0 THEN
			PERFORM sift.maintain('metrics_idx');
			COMMIT;
		END IF;
	END LOOP;
END $$;

SELECT sum(bytes) AS final_bytes FROM sift.parts('metrics_idx') WHERE kind = 'immutable' \gset
SELECT calls >= 1 AS compacted,
       round((:final_bytes + bytes_out)::numeric / GREATEST(:final_bytes, 1), 2) < 6.0 AS wa_under_6x
FROM sift._test_f2_compact_stats(false);
SELECT count(*) = 24576 AS metrics_count_ok FROM metrics;
SELECT count(*) = 0 AS metrics_check_ok FROM sift.check('metrics_idx', false, 100);
DROP TABLE metrics;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
