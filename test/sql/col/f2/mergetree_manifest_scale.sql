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

-- 1b. O(1) manifest commit WAL bytes at 100 vs 1,000+ parts on a sift_col index + bounded RSS.
CREATE TABLE facts_col (id int, entity_id int, metric bigint) WITH (autovacuum_enabled = false);
CREATE INDEX facts_col_idx ON facts_col USING sift_col (id, entity_id, metric);
SELECT sift._test_rss_peak_start() >= 0 AS col_rss_started;

DO $$
DECLARE b int;
BEGIN
	FOR b IN 1 .. 100 LOOP
		INSERT INTO facts_col VALUES (b, b % 16, b * 10);
		COMMIT;
	END LOOP;
END $$;

SELECT pg_current_wal_lsn() AS col_lsn0 \gset
DO $$
DECLARE b int;
BEGIN
	FOR b IN 101 .. 120 LOOP
		INSERT INTO facts_col VALUES (b, b % 16, b * 10);
		COMMIT;
	END LOOP;
END $$;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'col_lsn0') AS wal_col_small \gset

DO $$
DECLARE b int;
BEGIN
	FOR b IN 121 .. 1050 LOOP
		INSERT INTO facts_col VALUES (b, b % 16, b * 10);
		COMMIT;
	END LOOP;
END $$;

SELECT pg_current_wal_lsn() AS col_lsn1 \gset
DO $$
DECLARE b int;
BEGIN
	FOR b IN 1051 .. 1070 LOOP
		INSERT INTO facts_col VALUES (b, b % 16, b * 10);
		COMMIT;
	END LOOP;
END $$;
SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), :'col_lsn1') AS wal_col_large \gset
SELECT sift._test_rss_peak_stop() AS col_peak_rss \gset

SELECT count(*) >= 1000 AS col_has_many_parts,
       :wal_col_large < :wal_col_small * 2.5 AS col_wal_o1_manifest,
       :col_peak_rss < 256 * 1024 * 1024 AS col_rss_bounded
FROM sift.parts('facts_col_idx') WHERE kind = 'immutable';
SELECT count(*) = 1070 AS facts_col_count_ok, sum(metric) = 5729850 AS facts_col_sum_ok FROM facts_col;
SELECT count(*) = 0 AS facts_col_check_ok FROM sift.check('facts_col_idx', false, 100);
DROP TABLE facts_col;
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

-- 3. Continuous streaming ingest write-amplification < 6x (tiered compaction, no O(N^2) L2 rewrite)
--    with mixed Format 2.0 (hdr_version = 1) + Format 2.1 (hdr_version = 2) parts and parallel
--    Sift Aggregate + Sift Hash Join parity before and after compaction.
CREATE TABLE dim_ent (entity_id int PRIMARY KEY, label text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dim_ent SELECT g, 'ent_' || (g % 10) FROM generate_series(1, 200) g;
VACUUM (FREEZE, ANALYZE) dim_ent;

SET sift.format_version = '2.0';
CREATE TABLE metrics (id bigint, entity_id int, dim_id int, val bigint) WITH (autovacuum_enabled = false);
INSERT INTO metrics
SELECT g, 1 + (g % 200), g % 12, g % 1000
FROM generate_series(1, 4096) g;
CREATE INDEX metrics_idx ON metrics USING sift_col (id, entity_id, dim_id, val) WITH (key_order = 'entity_id, id');
RESET sift.format_version;
SELECT sift._test_f2_upgrade_format('metrics_idx', 1, 0) AS metrics_upgraded;
SELECT (sift._test_f2_compact_stats(true)).calls >= 0 AS reset_stats;

CREATE FUNCTION pg_temp.check_par_mixed(q text, expect_provider text)
RETURNS TABLE (provider_ok bool, workers_ok bool, diff_rows bigint) LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
BEGIN
	SET LOCAL max_parallel_workers_per_gather = 2;
	SET LOCAL parallel_setup_cost = 0;
	SET LOCAL parallel_tuple_cost = 0;
	SET LOCAL min_parallel_table_scan_size = 0;
	SET LOCAL min_parallel_index_scan_size = 0;
	SET LOCAL sift.enable_agg = on;
	IF expect_provider = 'Sift Hash Join' THEN
		SET LOCAL sift.agg_force = off;
		SET LOCAL enable_hashjoin = off;
		SET LOCAL enable_mergejoin = off;
		SET LOCAL enable_nestloop = off;
	ELSE
		SET LOCAL sift.agg_force = on;
	END IF;
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
	WITH RECURSIVE nodes(n) AS (
		SELECT plan->0->'Plan'
		UNION ALL
		SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
	)
	SELECT
		bool_or(n->>'Custom Plan Provider' = expect_provider),
		bool_or(COALESCE((n->>'Workers Launched')::int, 0) >= 1)
	INTO provider_ok, workers_ok
	FROM nodes;
	EXECUTE 'CREATE TEMP TABLE _p_on ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL enable_hashjoin = on;
	SET LOCAL enable_mergejoin = on;
	SET LOCAL enable_nestloop = on;
	EXECUTE 'CREATE TEMP TABLE _p_off ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO diff_rows FROM (
		(TABLE _p_on EXCEPT ALL TABLE _p_off)
		UNION ALL
		(TABLE _p_off EXCEPT ALL TABLE _p_on)
	) d;
	DROP TABLE _p_on, _p_off;
	RETURN NEXT;
END $$;

-- Stream initial 2.1 batches without compacting so Format 2.0 and Format 2.1 parts coexist.
DO $$
DECLARE b int;
BEGIN
	FOR b IN 1 .. 6 LOOP
		INSERT INTO metrics
		SELECT b * 4096 + g, 1 + (g % 200), g % 12, (b * 4096 + g) % 1000
		FROM generate_series(1, 1024) g;
		COMMIT;
	END LOOP;
END $$;
SELECT sift.promote('metrics_idx') >= 0 AS mixed_promoted;
ANALYZE metrics;

SELECT count(*) FILTER (WHERE hdr_version = 1) > 0 AS mixed_has_20,
       count(*) FILTER (WHERE hdr_version >= 2) > 0 AS mixed_has_21
FROM sift._test_f2_part_versions('metrics_idx');

SELECT 'pre_compact_par_agg' AS stage, * FROM pg_temp.check_par_mixed(
	'SELECT dim_id, count(*), sum(val) FROM metrics GROUP BY dim_id',
	'Sift Aggregate'
);
SELECT 'pre_compact_par_join' AS stage, * FROM pg_temp.check_par_mixed(
	'SELECT m.id, d.label FROM metrics m JOIN dim_ent d ON d.entity_id = m.entity_id WHERE m.dim_id < 4',
	'Sift Hash Join'
);

-- Continue continuous streaming ingest with tiered compaction (no O(N^2) L2 rewrite).
DO $$
DECLARE b int;
BEGIN
	FOR b IN 7 .. 23 LOOP
		INSERT INTO metrics
		SELECT b * 4096 + g, 1 + (g % 200), g % 12, (b * 4096 + g) % 1000
		FROM generate_series(1, 1024) g;
		COMMIT;
		IF (b + 1) % 4 = 0 THEN
			PERFORM sift.maintain('metrics_idx');
			COMMIT;
		END IF;
	END LOOP;
END $$;
ANALYZE metrics;

SELECT sum(bytes) AS final_bytes FROM sift.parts('metrics_idx') WHERE kind = 'immutable' \gset
SELECT calls >= 1 AS compacted,
       round((:final_bytes + bytes_out)::numeric / GREATEST(:final_bytes, 1), 2) < 6.0 AS wa_under_6x
FROM sift._test_f2_compact_stats(false);

SELECT 'post_compact_par_agg' AS stage, * FROM pg_temp.check_par_mixed(
	'SELECT dim_id, count(*), sum(val) FROM metrics GROUP BY dim_id',
	'Sift Aggregate'
);
SELECT 'post_compact_par_join' AS stage, * FROM pg_temp.check_par_mixed(
	'SELECT m.id, d.label FROM metrics m JOIN dim_ent d ON d.entity_id = m.entity_id WHERE m.dim_id < 4',
	'Sift Hash Join'
);

SELECT count(*) = 27648 AS metrics_count_ok FROM metrics;
SELECT count(*) = 0 AS metrics_check_ok FROM sift.check('metrics_idx', false, 100);
DROP TABLE metrics, dim_ent;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
